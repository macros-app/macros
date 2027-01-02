;; requires: core completion hooks modeline minor-mode

;; abbrev — Emacs-style abbreviations, the Macros port of `abbrev`.
;; See web/content/docs/abbrev.md for the user-facing docs (including the
;; snippet-clash guidance). An abbrev is a short word that expands to something longer via an explicit
;; command (`expand-abbrev`, bound to C-x ' by default — rebind freely; if the
;; binding clashes with yasnippet, that binding choice is yours).
;;
;;   (define-abbrev 'global-abbrev-table "teh" "the")          ; global
;;   (define-abbrev 'rust-mode-abbrev-table "fnr" "fn $0")     ; rust-mode only
;;   (define-abbrev 'global-abbrev-table "ie" "i.e." #f
;;                  '(:case-fixed #t))                         ; with props
;;
;; Props (plist): :case-fixed, :enable-function, :ts-context.
;;
;; `abbrev-mode` is the buffer-local minor mode: while on in a buffer, abbrevs
;; appear as a completion-at-point source and the mode line shows the
;; `abbrev` indicator. Expansion itself is MANUAL for now — typing-time
;; expansion (Emacs's auto-expand on a word terminator) is planned once
;; Macros has real minor-mode support; `abbrev-mode` is where it will
;; attach. Tables auto-save silently on exit
;; (`save-abbrevs` 'silent, set-save-abbrevs to change) to
;; `abbrev-file-name` (set-abbrev-file-name), and the file is read back on
;; after-init-hook. Defines made while startup runs count as :system, so the
;; file only holds abbrevs added interactively.
;;
;; There is no command-free magic beyond that: expansion happens when you run `expand-abbrev` (or,
;; optionally, on insert-exit — see set-abbrev-expand-on-insert-exit). Case
;; rules: TEH → THE, Teh → The, and
;; `:case-fixed` expansions insert exactly as defined. Anonymous procedures as
;; hooks/predicates don't persist to the abbrev file — use 'symbol names.
;;
;; COMMANDS & API
;;   expand-abbrev (C-x ')   replace the word before point with its expansion;
;;                           silent no-op when :enable-function/:ts-context decline
;;   abbrev-mode (M-x)       buffer-local minor mode: the abbrev completion
;;                           source + the mode-line indicator (typing-time
;;                           expansion is planned for when real minor-mode
;;                           support lands)
;;   set-abbrev-mode-default #t   enable abbrev-mode by default: every buffer
;;                           gets it at its first activation (init.scm)
;;   add-global-abbrev (C-x a g)     define an abbrev interactively: the word
;;   add-mode-abbrev (C-x a m)       (or region) before point is the expansion,
;;   inverse-add-global-abbrev       the name (or, for the inverse pair, the
;;   inverse-add-mode-abbrev         expansion) is read from the minibuffer —
;;                           inverse-add then expands the word in place
;;   unexpand-abbrev (M-x)   restore the abbrev of the last expansion
;;   abbrev-prefix-mark (C-x a -)    prefix trick: type prefix, mark, type
;;                           abbrev, expand — the hyphen is removed
;;   define-abbrev           (TABLE NAME EXPANSION &optional HOOK PROPS) —
;;                           Emacs signature; TABLE is a quoted symbol;
;;                           EXPANSION #f undefines the abbrev
;;   define-global-abbrev    (NAME EXPANSION &optional HOOK PROPS) — plain
;;                           user abbrev in the global table (not :system)
;;   define-abbrev-table     (SYMBOL DEFINITIONS &optional DOCSTRING PROPS);
;;                           :parents names tables tried before the global one;
;;                           definitions default to :system #t (Emacs rule)
;;   clear-abbrev, abbrev-symbol, abbrev-table-p
;;   write-abbrev-file / read-abbrev-file      explicit persistence (Scheme data)
;;   set-save-abbrevs / set-abbrev-file-name  'silent by default (auto-save on
;;                           exit to ~/.config/macros/abbrevs.scm, no messages);
;;                           no file is written while no abbrevs exist
;;   set-abbrev-capf-min-prefix           shortest prefix abbrev completion
;;                                        answers (default 2)
;;   set-abbrev-expand-on-insert-exit     expand silently when leaving evil /
;;                                        helix insert mode with escape
;;
;; PROPS
;;   :case-fixed #t         insert the expansion exactly as defined
;;   :enable-function pred  proc or 'symbol taking the abbrev; #f declines
;;                          silently (checked first)
;;   :ts-context "X"        expand only inside a matching tree-sitter node
;;                          (space-separated list; '@' optional). Resolved
;;                          synchronously at expansion time via ts-ancestors;
;;                          in a grammar-less buffer the abbrev never expands.
;;                          With multiple cursors this follows the primary
;;                          cursor only.
;;   :system #t / 'force    "system" abbreviation: NOT saved to the abbrev
;;                          file (define it in init.scm instead). A system
;;                          abbrev will not overwrite a non-system abbrev of
;;                          the same name unless :system is 'force.

;; table-name -> hash of abbrev -> property alist
(define *abbrev-tables* (hash))

;; #t while startup runs (bundled scripts + init.scm): define-abbrev then
;; marks its definitions :system unless they name their own :system. Flipped
;; off on after-init-hook (abbrev--after-init), together with reading the
;; saved abbrev file back in.
(define *abbrev--init-phase* #t)
(set! *abbrev--init-phase* *abbrev--init-phase*)  ; mutated in abbrev.scm; keep Steel from constant-folding

;; :ts-context — syntax-context predicate --------------------------------------
;; (define-abbrev 'prog-mode-abbrev-table "x" "y" #f '(:ts-context "@comment"))
;; expands only when the abbrev sits inside a comment (a space-separated list
;; also works: '(:ts-context "@comment @string")). Names may carry the '@' of
;; tree-sitter highlight captures or be bare words; either way the enclosing
;; node KIND just has to contain the name (so "comment" matches the
;; line_comment/block_comment/comment node kinds across grammars).
;;
;; (ts-ancestors pos) is a synchronous read over the published snapshot, so
;; :ts-context resolves the enclosing node chain at expansion time — no cache,
;; no hook, no staleness. In a grammar-less buffer it returns '() and an abbrev
;; with :ts-context simply never expands — a visible, documented degradation.

;; Drop the leading '@' of a capture-style name, if any.
(define (abbrev--strip-at n)
  (if (and (> (string-length n) 0) (string=? "@" (substring n 0 1)))
      (substring n 1 (string-length n))
      n))

;; #t when NODE-KIND is one of NAMES (a '@'-stripped context name), either
;; exactly or by substring — so "comment" matches line_comment/block_comment.
(define (abbrev--kind-match? kind names)
  (cond ((null? names) #f)
        ((or (string=? kind (car names))
             (string-contains? kind (car names)))
         #t)
        (else (abbrev--kind-match? kind (cdr names)))))

;; True when the entry has no :ts-context, or one of its context names matches
;; an enclosing node kind whose span overlaps START..END (byte offsets).
;; (ts-ancestors) yields a flat (kind start end …) list, innermost first.
(define (abbrev--ts-context-ok entry start end)
  (let ((want (cdr (assoc 'ts-context entry))))
    (or (not want)
        (let ((names (map abbrev--strip-at (non-empty-lines (replace-regexp-in-string " " "\n" want)))))
          (let loop ((cs (ts-ancestors start)))
            (cond ((< (length cs) 3) #f)
                  ((and (abbrev--kind-match? (nth cs 0) names)
                        (<= (nth cs 1) end)     ; overlap test: the
                        (>= (nth cs 2) start))  ; spans share bytes
                   #t)
                  (else (loop (cdr (cdr (cdr cs)))))))))))

;; --- tables ------------------------------------------------------------------
;; An abbrev table is a Steel hash: abbrev string -> property alist:
;;   ((expansion . "…") (hook . #f|proc-or-symbol) (case-fixed . bool)
;;    (enable-function . #f|proc-or-symbol) (ts-context . #f|"@comment"))
;; Tables live in *abbrev-tables* keyed by name; "global-abbrev-table" always
;; exists; a mode's table is "<mode>-abbrev-table", created on demand.

(define (abbrev--get-table name)
  (let ((t (hash-try-get *abbrev-tables* name)))
    (if t t (hash))))

(define (abbrev--put-table name t)
  (set! *abbrev-tables* (hash-insert *abbrev-tables* name t)))

(define (abbrev--plist-get plist key)
  (let ((v (plist-get plist key)))
    (if v (abbrev--unquote v) #f)))

;; Inside a quoted plist, '(:enable-function 'pred) stores (quote pred), not
;; pred — peel one quote level so prop values come out usable.
(define (abbrev--unquote x)
  (if (and (pair? x) (eq? (car x) 'quote))
      (cadr x)
      x))

;; #t when KEY occurs in PLIST (even with a false value) — unlike
;; abbrev--plist-get, which cannot distinguish (:system #f) from absence.
(define (abbrev--plist-has? key plist) (plist-has? plist key))

;; (define-abbrev-table SYMBOL DEFINITIONS &optional DOCSTRING &rest PROPS)
;; Emacs signature. SYMBOL is the quoted table name; DEFINITIONS is a list of
;; (NAME EXPANSION [HOOK [PROPS]]) lists. PROPS: (:parents '(other-table …)).
;; The table need not pre-exist an abbreviation — define-abbrev creates any
;; table on demand — but this is how users declare a table for a mode (or a
;; mode GROUP, via :parents) explicitly, Emacs-style.
;;   (define-abbrev-table 'prog-mode-abbrev-table '()
;;     "Shared across all prog modes" '(:parents '()))
;;   (define-abbrev-table 'rust-mode-abbrev-table '()
;;     nil '(:parents '(prog-mode-abbrev-table)))
(define (define-abbrev-table symbol definitions . rest)
  (let* ((props (let scan ((xs rest))
                  ;; The PROPS plist is the last trailing list argument that
                  ;; starts with a keyword; skip a docstring/#f before it.
                  ;; (steel-core's `last` misbehaves on this shape, so walk
                  ;; manually.)
                  (cond ((null? xs) '())
                        ((null? (cdr xs))
                         (if (and (pair? (car xs))
                                  (not (string? (car (car xs)))))
                             (car xs)
                             '()))
                        (else (scan (cdr xs))))))
         (parents (abbrev--plist-get props ':parents))
         (tname (symbol->string symbol))
         (t (abbrev--get-table tname)))
    (when parents (abbrev--put-parents tname parents))
    ;; definitions: ((name expansion [hook [props]]) …)
    ;; Emacs rule: abbrevs declared via define-abbrev-table are SYSTEM abbrevs
    ;; (:system #t) — they are not saved to the user's abbrev file. A definition
    ;; that names its own :system keeps that value.
    (for-each
     (lambda (d)
       ;; no cadddr in this Steel build — use list-ref
       (let ((dprops (if (> (length d) 3) (list-ref d 3) '())))
         (apply define-abbrev
                symbol (car d) (cadr d)
                (append (if (> (length d) 2) (list (list-ref d 2)) '(#f))
                        ;; Default to :system #t only when the definition
                        ;; doesn't name its own :system (a bare (:system #f)
                        ;; means the user wants a savable abbrev here).
                        (list (if (abbrev--plist-has? ':system dprops)
                                  dprops
                                  (append dprops '(:system #t))))))))
     definitions)))

;; :parents — list of table names tried after the local table, before global.
(define *abbrev-table-parents* (hash))   ; table-name -> list of parent names
(define (abbrev--put-parents tname parents)
  (set! *abbrev-table-parents*
        (hash-insert *abbrev-table-parents* tname
                     ;; Accept both '(:parents (a b)) and '(:parents '(a b)):
                     ;; the inner quote leaves (quote a) elements behind.
                     ;; Names normalize to strings (table keys are strings).
                     (map (lambda (p)
                            (let ((u (abbrev--unquote p)))
                              (if (symbol? u) (symbol->string u) u)))
                          parents))))

;; (abbrev-table-p SYMBOL) — #t when SYMBOL names an existing abbrev table.
(define (abbrev-table-p symbol)
  (let ((t (hash-try-get *abbrev-tables* (symbol->string symbol))))
    (if t #t #f)))

;; (define-abbrev TABLE NAME EXPANSION &optional HOOK PROPS) — Emacs signature.
;; TABLE is a quoted symbol ('global-abbrev-table, 'rust-mode-abbrev-table, …).
;; HOOK is a procedure or 'symbol run after expansion (pass #f for none).
;; PROPS is a plist: (:case-fixed #t :enable-function 'pred :ts-context "X"
;;                    :system #t|'force).
;; :system marks a "system" abbrev: it is excluded from the saved abbrev file
;; (define those in init.scm) and will not overwrite an existing NON-system
;; abbrev of the same name unless :system is 'force (Emacs rule). Defines made
;; during the init phase become system abbrevs automatically — see
;; *abbrev--init-phase*.
;; Redefining an abbrev REPLACES it (hash-insert semantics).
(define (define-abbrev table name expansion . rest)
  (let* ((hook (if (null? rest) #f (car rest)))
         (props (if (or (null? rest) (null? (cdr rest))) '() (cadr rest)))
         (tname (symbol->string table))
         (t (abbrev--get-table tname))
         (existing (hash-try-get t name))
         ;; Anything defined while the init phase runs (bundled scripts +
         ;; init.scm) counts as a system abbrev unless it names its own
         ;; :system — the abbrev file only holds abbrevs added interactively,
         ;; so startup definitions never double up with the saved file.
         (system-flag (if (and *abbrev--init-phase*
                               (not (abbrev--plist-has? ':system props)))
                          #t
                          (abbrev--plist-get props ':system)))
         ;; Store #t for 'force — like Emacs, the force value itself is not kept.
         (system-val (if (eq? system-flag 'force) #t system-flag))
         (entry (list (cons 'expansion expansion)
                      (cons 'hook hook)
                      (cons 'case-fixed (abbrev--plist-get props ':case-fixed))
                      (cons 'enable-function (abbrev--plist-get props ':enable-function))
                      (cons 'ts-context (abbrev--plist-get props ':ts-context))
                      (cons 'system system-val))))
    ;; A system abbrev does not overwrite a non-system abbrev that already has
    ;; an expansion, unless :system is 'force (Emacs's protection rule).
    ;; EXPANSION #f undefines the abbrev (Emacs rule).
    (cond ((not expansion)
           (abbrev--put-table tname (hash-remove t name))
           ;; Say so only when something was actually removed — a misspelled
           ;; name shouldn't announce an undefinition that never happened.
           (when existing
             (message (string-append "Undefined abbrev: " name)))
           name)
          ((and system-flag
                (not (eq? system-flag 'force))
                existing
                (cdr (assoc 'expansion existing))
                (not (cdr (assoc 'system existing))))
           ;; Skipped — the user's abbrev wins. Say so: a silent no-op here
           ;; would look like the system abbrev "didn't take".
           (message (string-append "abbrev: system definition of \"" name
                                   "\" in " tname
                                   " skipped — a user abbrev already defines it"))
           name)
          (else
           (abbrev--put-table tname (hash-insert t name entry))
           name))))

;; (define-global-abbrev NAME EXPANSION &optional HOOK PROPS) — convenience
;; form: define-abbrev into 'global-abbrev-table. Not :system; for abbrevs
;; that should never reach the abbrev file use define-abbrev with :system.
(define (define-global-abbrev name expansion . rest)
  (apply define-abbrev 'global-abbrev-table name expansion rest))

;; (clear-abbrev [table]) — remove every abbrev from TABLE (default global).
(define (clear-abbrev . table)
  (abbrev--put-table
   (symbol->string (if (null? table) 'global-abbrev-table (car table))) (hash)))

;; (abbrev-symbol abbrev [local-table]) — the property alist for ABBREV.
;; Resolution order: local (mode) table → :parents (in list order, via
;; *abbrev-table-parents*) → global. #f when none has it. LOCAL-TABLE may be
;; given as the bare language name ("rust"), a mode symbol ('rust-mode), or a
;; full table name ('rust-mode-abbrev-table); when omitted, the current
;; buffer's major mode table is used.
;;
;; Table-name normalization: `major-mode` returns the bare language name
;; ("rust", "python" — see register_snapshot_read "major-mode"), while a
;; mode's abbrev table is "<mode>-abbrev-table" (rust → rust-mode-abbrev-table,
;; per the (add-hook "rust" …) naming in language-modes.scm). A name that
;; already ends in -mode takes just "-abbrev-table"; a full table name is kept.
(define (abbrev--ends-with? n suffix)
  (let ((gl (string-length n)) (sl (string-length suffix)))
    (and (>= gl sl)
         (string=? (substring n (- gl sl) gl) suffix))))

(define (abbrev--local-table-name given)
  (let ((n (if (symbol? given) (symbol->string given) given)))
    (cond ((abbrev--ends-with? n "-abbrev-table") n)
          ((abbrev--ends-with? n "-mode") (string-append n "-abbrev-table"))
          (else (string-append n "-mode-abbrev-table")))))

;; The tables to search for the current buffer, in order: local, its :parents,
;; global. Shared by abbrev-symbol and abbrev-capf so the two can't drift.
;; LOCAL is a bare language name, a mode symbol, or a full table name.
(define (abbrev--table-chain local)
  (let* ((local-name (abbrev--local-table-name local))
         (parents (or (hash-try-get *abbrev-table-parents* local-name) '()))
         (chain (cons local-name parents)))
    ;; Global last, unless the chain already reaches it (local table IS
    ;; global, or a parent declares it) — searching it twice is harmless but
    ;; the capf would pay for the wasted pass.
    (if (member "global-abbrev-table" chain)
        chain
        (append chain (list "global-abbrev-table")))))

(define (abbrev-symbol abbrev . local)
  (abbrev--find-in (abbrev--table-chain
                    (if (null? local) (major-mode) (car local)))
                   abbrev))

(define (abbrev--find-in names abbrev)
  ;; Emacs looks the abbrev up case-sensitively first, then case-folded —
  ;; unless the entry is :case-fixed, which demands an exact match.
  (if (null? names)
      #f
      (let* ((table (abbrev--get-table (car names)))
             (hit (hash-try-get table abbrev)))
        (if hit
            hit
            (let ((folded (hash-try-get table (string-downcase abbrev))))
              (if (and folded
                       (not (cdr (assoc 'case-fixed folded))))
                  folded
                  (abbrev--find-in (cdr names) abbrev)))))))

;; --- expansion ---------------------------------------------------------------
(define (abbrev--word-char? s) (>= (string-match "[A-Za-z0-9_]" s) 0))

;; (start . word) for the identifier ending at byte POS, or #f. Char-safe:
;; buffer offsets are BYTES but the scan walks the CHARACTERS of a byte
;; window (string->list; the window read snaps to char boundaries), then
;; converts the word back to a byte span with utf8-length — multi-byte text
;; (`café`) is never sliced mid-codepoint and never shifts the span. A word
;; longer than the window is not an abbrev; #f.
(define (abbrev--trailing-word-at pos)
  (let* ((from (max 0 (- pos 256)))
         (cs (reverse (string->list (buffer-substring from pos)))))
    (let loop ((rest cs) (wordc '()))
      (cond ((and (pair? rest) (abbrev--word-char? (string (car rest))))
             (if (= (length wordc) 128)
                 #f  ; over-long word: not an abbrev
                 (loop (cdr rest) (cons (car rest) wordc))))
            ((null? wordc) #f)
            (else (let ((word (list->string wordc)))
                    (cons (- pos (utf8-length word)) word)))))))

;; (start . word) for the identifier ending at point, or #f.
(define (abbrev--word-before) (abbrev--trailing-word-at (point)))

;; Case rule (Emacs default; skipped when :case-fixed is set):
;;   typed all-caps -> expansion all-caps     TEH -> THE
;;   Capitalized    -> Capitalized expansion  Teh -> The
;;   otherwise      -> expansion as defined
;; ASCII letters only: non-ASCII abbrevs (`café`) get the literal expansion.
(define (abbrev--apply-case word expansion entry)
  (if (cdr (assoc 'case-fixed entry))
      expansion
      (let ((all-upper? (abbrev--all-upper? word))
            (first-upper? (let ((cs (filter abbrev--alpha? (string->list word))))
                            (and (> (length cs) 0) (abbrev--upper? (car cs))))))
        (cond (all-upper? (string-upcase expansion))
              (first-upper?
               (string-append (string-upcase (substring expansion 0 1))
                              (substring expansion 1 (string-length expansion))))
              (else expansion)))))

;; NOTE: steel-core has no every? / char-upper-case? — hand-rolled below.
(define (abbrev--alpha? c) (or (abbrev--upper? c) (char<=? #\a c #\z)))
(define (abbrev--upper? c) (char<=? #\A c #\Z))
(define (abbrev--all-upper? word)
  (let ((cs (filter abbrev--alpha? (string->list word))))
    (and (> (length cs) 0)
         (let loop ((cs cs))
           (cond ((null? cs) #t)
                 ((abbrev--upper? (car cs)) (loop (cdr cs)))
                 (else #f))))))

;; HOOK and :enable-function accept a procedure or a 'symbol name (the same
;; convention as hooks.scm). Called with one argument.
(define (abbrev--call-pred f arg)
  (cond ((procedure? f) (f arg))
        ;; Escape ARG for the string literal — an expansion containing `"`
        ;; must not break out of the eval-string (code injection).
        ((symbol? f) (eval-string (string-append "(" (symbol->string f)
                                                 " \"" (abbrev--escape arg) "\")")))
        (else #f)))

;; Shared expansion core: replace the word (START . END) — WORD is the abbrev
;; name as typed — with EXP, then run HOOK. Queued edits apply in order
;; (yasnippet.scm): delete the abbrev, then insert the expansion at its
;; start. Used by expand-abbrev and the Records (WORD EXP START BUFFER) for
;; unexpand-abbrev.
(define *abbrev-last* #f)

(define (abbrev--expand-at start end word exp hook)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin
        (set! *abbrev-last*
              (list word exp start (current-buffer)))
        (delete-region start end)
        (goto-char start)
        (insert exp)
        (when hook (abbrev--call-pred hook exp)))))

;; The predicate chain shared by every expansion entry point: find the
;; abbrev, run :enable-function then :ts-context, apply case rules, expand.
;; Replaces the byte span START..END (WORD is the abbrev name as typed —
;; it may be shorter than the span, e.g. the prefix-mark hyphen). Returns #f
;; when a predicate declined (silent, like Emacs).
(define (abbrev--expand-named start end word)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((entry (abbrev-symbol word)))
        (cond
          ((not entry)
           (message (string-append "No abbrev: " word)))
          ((let ((pred (cdr (assoc 'enable-function entry))))
             (and pred (not (abbrev--call-pred pred word))))
           #f)  ; predicate declined — stay silent, like Emacs
          ;; Buffer offsets are BYTES for the span; WORD only shapes the lookup
          ;; and the case rules, so no char/byte arithmetic on it here.
          ((not (abbrev--ts-context-ok entry start end))
           #f)  ; wrong syntax context — silent
          (else
           (let ((exp (abbrev--apply-case word
                                          (cdr (assoc 'expansion entry))
                                          entry)))
             (abbrev--expand-at start end word exp
                                (cdr (assoc 'hook entry)))
             (message (string-append "Expanded: " word))))))))

;; Scheme string literal escaping for the serialized forms: backslash and
;; quote, then ANY control char (<32 — \n, \t, \r, …) uniformly as a \u{hex};
;; escape (steel's lexer reads \u{…} in string literals), so every control
;; character round-trips.
(define (abbrev--escape s)
  (let ((unquoted (string-replace
                   (string-replace s "\\" "\\\\")
                   "\"" "\\\"")))
    (let loop ((cs (string->list unquoted)) (out (list)))
      (cond ((null? cs) (list->string (reverse out)))
            ((< (char->integer (car cs)) 32)
             (loop (cdr cs)
                   (append (reverse (string->list
                                     (string-append "\\u{"
                                                    (number->string
                                                     (char->integer (car cs)) 16)
                                                    "};")))
                           out)))
            (else (loop (cdr cs) (cons (car cs) out)))))))
