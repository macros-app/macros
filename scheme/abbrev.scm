;; requires: core completion hooks modeline minor-mode abbrev-tables
;; Abbrev interactive definition, abbrev-mode minor mode, and persistence.

;; --- interactive definition (Emacs add-*-abbrev) -----------------------------
;; Emacs's define-at-point commands: the expansion is the word (or region)
;; before point, the name is read from the minibuffer — and the inverse pair
;; reads the expansion instead, then expands in place. No prefix-argument
;; word counts; the region or one word is the expansion (arg 0 / default).

(define (abbrev--define-interactively tname kind)
  (let ((exp (if (region-active?)
                 (buffer-substring (region-beginning) (region-end))
                 (let ((wb (abbrev--word-before)))
                   (if wb (cdr wb) #f)))))
    (if (not exp)
        (message (string-append "No " kind " abbrev: nothing before point"))
        (read-string
         (string-append "Define " kind " abbrev that expands into \"" exp "\": ")
         (lambda (name)
           (if (string=? name "")
               (message "No abbrev name given")
               (begin
                 (define-abbrev (string->symbol tname) name exp)
                 (message (string-append "Defined " kind " abbrev: "
                                         name " -> " exp)))))))))

(define (abbrev--inverse-add-interactively tname kind)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((wb (abbrev--word-before)))
        (if (not wb)
            (message (string-append "No " kind " abbrev: nothing before point"))
            (read-string
             (string-append "Expansion for " kind " abbrev \"" (cdr wb) "\": ")
             (lambda (exp)
               (cond
                 ((buffer-read-only?) (message "Buffer is read-only"))
                 ((string=? exp "") (message "No expansion given"))
                 (else
                   (define-abbrev (string->symbol tname) (cdr wb) exp)
                   ;; Expand the word in place, like inverse-add-abbrev.
                   (delete-region (car wb) (point))
                   (goto-char (car wb))
                   (insert exp)
                   (message (string-append "Defined " kind " abbrev: "
                                           (cdr wb)))))))))))

(define (add-global-abbrev)
  (abbrev--define-interactively "global-abbrev-table" "global"))

(define (add-mode-abbrev)
  (abbrev--define-interactively
   (string-append (major-mode) "-mode-abbrev-table") "mode"))

(define (inverse-add-global-abbrev)
  (abbrev--inverse-add-interactively "global-abbrev-table" "global"))

(define (inverse-add-mode-abbrev)
  (abbrev--inverse-add-interactively
   (string-append (major-mode) "-mode-abbrev-table") "mode"))

(register-command 'add-global-abbrev)
(register-command 'add-mode-abbrev)
(register-command 'inverse-add-global-abbrev)
(register-command 'inverse-add-mode-abbrev)
(define-key "fundamental" "ctrl-x a g" 'add-global-abbrev)
(define-key "fundamental" "ctrl-x a m" 'add-mode-abbrev)
(define-key "fundamental" "ctrl-x a i g" 'inverse-add-global-abbrev)
(define-key "fundamental" "ctrl-x a i m" 'inverse-add-mode-abbrev)

;; --- unexpand-abbrev ----------------------------------------------------------
;; Undo the last expansion without touching anything edited since: the
;; expansion text is replaced by the abbrev name as it was typed. The record
;; (kept by abbrev--expand-at, above) is scoped to the buffer it expanded in —
;; a stale record from another buffer must not rewrite text here. (Unbound by
;; default, like Emacs: undo lives on C-x C-u / C-/ and C-x u is too easy to
;; fat-finger for it.)

(define (unexpand-abbrev)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((rec *abbrev-last*))
        (if (and rec (string=? (nth rec 3) (current-buffer)))
            (let* ((word (nth rec 0))
                   (exp (nth rec 1))
                   (start (nth rec 2))
                   ;; buffer offsets are BYTES; string-length counts chars.
                   (end (+ start (utf8-length exp))))
              (if (and (>= start 0)
                       (<= end (point-max))
                       (string=? (buffer-substring start end) exp))
                  (begin
                    (delete-region start end)
                    (goto-char start)
                    (insert word)
                    (set! *abbrev-last* #f)
                    (message "Unexpanded"))
                  (message "No abbrev expansion at its original location")))
            (message "No abbrev expansion to undo")))))

(register-command 'unexpand-abbrev)

;; --- abbrev-prefix-mark ---------------------------------------------------------
;; Emacs's prefix trick: type the prefix, run this (a hyphen is inserted),
;; type the abbrev, then expand — the expansion replaces the abbrev and the
;; hyphen goes away, leaving prefix + expansion. The mark carries its buffer:
;; switching buffers disarms it rather than expanding at a stale position.
(define *abbrev--prefix-mark* #f)   ; (position buffer) while armed

(define (abbrev-prefix-mark)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (begin
        (set! *abbrev--prefix-mark* (list (point) (current-buffer)))
        (insert "-")
        (message "Abbrev prefix marked"))))

;; The abbrev starts at the mark; the hyphen the mark inserted is part of the
;; replaced span, so prefix + expansion remain and the hyphen goes away. The
;; word is read from the UN-deleted buffer — queued edits (the hyphen insert,
;; the expansion's own edits) are not visible until the command batch
;; applies — and the lookup strips the hyphen instead of relying on deleting
;; it mid-eval. A stale mark (marked in another buffer) falls back to
;; word-before-point rather than touching text at a random position; nothing
;; typed after the hyphen falls back the same way.
(define (abbrev--expand-prefix-marked)
  (let ((start (nth *abbrev--prefix-mark* 0))
        (marked-buffer (nth *abbrev--prefix-mark* 1)))
    (set! *abbrev--prefix-mark* #f)
    (if (not (string=? marked-buffer (current-buffer)))
        (let ((wb (abbrev--word-before)))
          (if (not wb)
              (message "No word before point")
              (abbrev--expand-named (car wb) (point) (cdr wb))))
        (if (and (< start (point))
                 (string=? (buffer-substring start (+ start 1)) "-"))
            ;; Lookup skips the hyphen; the replacement span keeps it, so the
            ;; expansion overwrites mark..point wholesale.
            (abbrev--expand-named start (point)
                                  (buffer-substring (+ start 1) (point)))
            (let ((wb (abbrev--word-before)))
              (if (not wb)
                  (message "No word before point")
                  (abbrev--expand-named (car wb) (point) (cdr wb))))))))

(register-command 'abbrev-prefix-mark)
(define-key "fundamental" "ctrl-x a -" 'abbrev-prefix-mark)

;; expand-abbrev — replace the word before point with its expansion (local
;; table first, then :parents, then global). Works whether or not
;; abbrev-mode is on, like Emacs. :enable-function runs first, then
;; :ts-context; the HOOK runs after a successful expansion. Primary cursor
;; only. With a prefix marked (abbrev-prefix-mark), the abbrev starts at the
;; mark instead of at the word before point.
(define (expand-abbrev)
  (if *abbrev--prefix-mark*
      (abbrev--expand-prefix-marked)
      (let ((wb (abbrev--word-before)))
        (if (not wb)
            (message "No word before point")
            (abbrev--expand-named (car wb) (point) (cdr wb))))))

(register-command 'expand-abbrev)
(define-key "fundamental" "ctrl-x '" 'expand-abbrev)

;; --- abbrev-mode: the buffer-local minor mode ---------------------------------
;; The Emacs `abbrev-mode` minor mode, a `define-minor-mode` mode: its on/off
;; state IS the buffer's mode stack (the " abbrev" lighter renders from the
;; stack entry, C-h m lists it, it survives a major-mode switch). Like Emacs,
;; it has a global default:
;;   * `abbrev-mode` (M-x) toggles the CURRENT buffer only;
;;   * `set-abbrev-mode-default` sets the mode's `:init-value` — #t pushes the
;;     mode onto every buffer at its FIRST activation (Emacs's "Customize this
;;     variable to non-nil to enable Abbrev mode by default in all buffers").
;;     A buffer that then turns itself off stays off. Buffers already activated
;;     when the default changes keep their state (call it from init.scm).

(define *abbrev-capf-registered* #f)
(define *abbrev-capf-min-prefix* 2)  ; decline prefixes shorter than this
(define (set-abbrev-capf-min-prefix n) (set! *abbrev-capf-min-prefix* n))

;; Reads the PRE-command snapshot (see the caveat in minor-mode.scm).
(define (abbrev--on?) (minor-mode-active? 'abbrev-mode))

;; The CAPF registers once, the first time the mode can be on anywhere (an
;; enable, or a #t default); it declines in buffers where the mode is off.
(define (abbrev--ensure-capf)
  (unless *abbrev-capf-registered*
    (set! *abbrev-capf-registered* #t)
    (add-completion-at-point-function "abbrev-capf")))

;; No after-change hook for now: auto-expansion is gone (see below), so
;; nothing should register on `after-change-functions`. The toggle, lighter
;; and completion source stay.
(define-minor-mode abbrev-mode
  "Toggle Abbrev mode in the current buffer (abbrev completion source)."
  :lighter " abbrev"
  (abbrev--ensure-capf))

;; Re-registering the def replaces only its init-value (same lighter); the
;; editor reads it at each buffer's first activation.
(define (set-abbrev-mode-default v)
  (when v (abbrev--ensure-capf))
  (register-minor-mode-def "abbrev-mode" " abbrev" v))

;; Completes a prefix against the full table chain (local, :parents, global —
;; the same resolution abbrev-symbol uses), earlier tables shadowing later.
;; Candidates are (text annotation) pairs — annotation = the expansion.
;; Flag-gated (there is no remove-completion-at-point-function primitive):
;; the CAPF registers once, on first enable, and declines with '() in
;; buffers where the mode is off. Registration order = priority order, so a
;; user who wants abbrevs before dabbrev enables abbrev-mode early in
;; init.scm.
(define (abbrev-capf prefix)
  (if (or (not (abbrev--on?))
          (< (string-length prefix) *abbrev-capf-min-prefix*))
      '()
      (let outer ((tables (abbrev--table-chain (major-mode))) (out '()))
        (if (null? tables)
            (reverse out)
            (let inner ((entries (hash->list (abbrev--get-table (car tables))))
                        (out out))
              (if (null? entries)
                  (outer (cdr tables) out)
                  (let ((a (car (car entries))) (entry (cdr (car entries))))
                    (if (and (abbrev--prefix? prefix a)
                             (not (string=? prefix a))
                             (not (assoc a out)))
                        (inner (cdr entries)
                               (cons (list a (cdr (assoc 'expansion entry))) out))
                        (inner (cdr entries) out)))))))))

(define (abbrev--prefix? prefix s)
  ;; steel-core has no string-prefix? — hand-rolled substring compare.
  (and (>= (string-length s) (string-length prefix))
       (string=? prefix (substring s 0 (string-length prefix)))))

;; Typing-time expansion (Emacs's expand-on-terminator) is deliberately NOT
;; implemented. It was removed because the hook's `(point)` runs one char
;; behind — the snapshot is published inside `edit()`, before `type_text`
;; calls `collapse_to` — and because `abbrev--expand-at` left the cursor
;; before the terminator while the guard was never cleared, so
;; `abbrev--guard-in-place?` blocked every later expansion in the buffer.
;; When this returns with real minor-mode support, test it end-to-end through
;; `type_text` (`teh teh `) — not with hand-set snapshots, which hid both.

;; --- expand-on-insert-exit ---------------------------------------------------
;; The `evil-want-abbrev-expand-on-insert-exit` analog: while enabled, leaving
;; insert mode (escape) expands the abbrev before point — silently. Mechanism:
;; `escape` in the evil/helix INSERT keymaps is rebound to a wrapper here
;; (never editing evil.scm/helix.scm); the state-exit command is invoked by
;; 'symbol name through eval-string, so this stays load-order safe no matter
;; where evil.scm/helix.scm land in the startup graph.
;; Disabling RESTORES the bindings that were in place before enabling
;; (key-binding), so a user's own escape binding is never overwritten — when
;; nothing was bound, the plain state-exit command goes back.

(define *abbrev-expand-on-insert-exit* #f)
;; ((mode . command) …) — the escape bindings captured on enable.
(define *abbrev--saved-escape* '())

;; Remember the current escape binding of MODE (an insert keymap), falling
;; back to DEFAULT when nothing is bound there yet.
(define (abbrev--save-escape mode default)
  (let ((cmd (key-binding mode "escape")))
    (set! *abbrev--saved-escape*
          (cons (cons mode (if (string=? cmd "") default cmd))
                (filter (lambda (b) (not (string=? (car b) mode)))
                        *abbrev--saved-escape*)))))

(define (set-abbrev-expand-on-insert-exit v)
  (set! *abbrev-expand-on-insert-exit* v)
  (if v
      (begin
        (abbrev--save-escape "evil-insert" "evil-normal-state")
        (abbrev--save-escape "helix-insert" "helix-normal-state")
        (bind-key "evil-insert" "escape" 'abbrev--evil-insert-exit)
        (bind-key "helix-insert" "escape" 'abbrev--helix-insert-exit))
      (begin
        (for-each (lambda (b) (bind-key (car b) "escape" (cdr b)))
                  *abbrev--saved-escape*)
        (set! *abbrev--saved-escape* '()))))

;; Expansion core shared with expand-abbrev: full predicate chain (case rules,
;; :enable-function, :ts-context) + hook, but SILENT — escape should not nag.
;; #t when an expansion happened.
(define (abbrev--maybe-expand-word)
  (let ((wb (abbrev--word-before)))
    (if (not wb)
        #f
        (let ((entry (abbrev-symbol (cdr wb))))
          (cond ((not entry) #f)
                ((let ((pred (cdr (assoc 'enable-function entry))))
                   (and pred (not (abbrev--call-pred pred (cdr wb)))))
                 #f)
                ((not (abbrev--ts-context-ok entry (car wb) (point)))
                 #f)
                (else
                 (abbrev--expand-at
                  (car wb) (point)
                  (cdr wb)
                  (abbrev--apply-case (cdr wb)
                                      (cdr (assoc 'expansion entry))
                                      entry)
                  (cdr (assoc 'hook entry)))
                 #t))))))

;; Shared insert-exit body: expand, then fall through to the state's own exit
;; command (by name — see the load-order note above).
(define (abbrev--insert-exit-common exit-name)
  (when *abbrev-expand-on-insert-exit*
    (abbrev--maybe-expand-word))
  (eval-string (string-append "(" exit-name ")")))

(define (abbrev--evil-insert-exit) (abbrev--insert-exit-common "evil-normal-state"))
(define (abbrev--helix-insert-exit) (abbrev--insert-exit-common "helix-normal-state"))

;; --- persistence -------------------------------------------------------------
;; The abbrev file is Scheme data: exactly the (define-abbrev …) forms that
;; rebuild the tables — so `read-abbrev-file` is just `load`, and any string
;; (quotes, newlines, tabs, any control char) round-trips through the escaped
;; literal. The file is read back on after-init-hook and rewritten on exit;
;; the in-memory tables are the source of truth, and re-reading replaces
;; entries (hash-insert semantics), never duplicates.
;; It is written only when at least one savable abbrev exists — an all-system
;; or all-anonymous table serializes to just ;; comments, and that is not a
;; save. Skipped system redefinitions (a user abbrev winning) announce
;; themselves in the echo area rather than failing silently.
;;
;; Round-trips: expansions, 'symbol hooks, prop plists, :parents (emitted as a
;; define-abbrev-table form). Does NOT round-trip: anonymous procedures (a
;; lambda hook/predicate) — the entry is skipped with a ;; comment naming the
;; abbrev; keep those definitions in init.scm.

(define *abbrev-file-name* "")   ; default set at the bottom of this section
(define *save-abbrevs* 'silent)  ; 'silent — auto-save on exit, no messages

;; Prop fragments: " :key value" pieces; only truthy props are emitted.
;; Anonymous procedures are not serializable — the whole entry is skipped.
(define (abbrev--prop-frag key val)
  (cond ((eq? val #t) (string-append " :" (symbol->string key) " #t"))
        ((symbol? val) (string-append " :" (symbol->string key) " '"
                                      (symbol->string val)))
        ((string? val) (string-append " :" (symbol->string key) " \""
                                      (abbrev--escape val) "\""))
        (else "")))

;; One (define-abbrev …) form for an entry, or #f when it can't round-trip.
;; System abbrevs are never serialized (Emacs rule: the abbrev file holds only
;; user abbrevs) — the caller leaves a ;; comment naming them.
(define (abbrev--entry-form tname name entry)
  (let ((exp (cdr (assoc 'expansion entry)))
        (hook (cdr (assoc 'hook entry)))
        (enable (cdr (assoc 'enable-function entry))))
    (cond ((cdr (assoc 'system entry)) #f)  ; system abbrev — never saved
          ((or (and hook (procedure? hook))
               (and enable (procedure? enable)))
           #f)  ; anonymous procedure — caller leaves a ;; comment
          (else
           (let* ((props (string-append
                          (if enable (abbrev--prop-frag 'enable-function enable) "")
                          (if (cdr (assoc 'case-fixed entry))
                              (abbrev--prop-frag 'case-fixed #t)
                              "")
                          (let ((ts (cdr (assoc 'ts-context entry))))
                            (if ts (abbrev--prop-frag 'ts-context ts) ""))))
                  (props-arg (if (> (string-length props) 0)
                                 (string-append " '(" props ")")
                                 ""))
                  (hook-arg (cond ((not hook) "#f")
                                  ((symbol? hook)
                                   (string-append "'" (symbol->string hook)))
                                  (else "#f"))))
             (string-append "(define-abbrev '" tname
                            " \"" (abbrev--escape name) "\""
                            " \"" (abbrev--escape exp) "\""
                            " " hook-arg props-arg ")"))))))

;; (define-abbrev-table 'name '() #f '(:parents '(…))) for :parents declarations.
(define (abbrev--parents-forms)
  (let loop ((ts (hash->list *abbrev-table-parents*)) (out '()))
    (if (null? ts)
        (apply string-append (reverse out))
        (let* ((tname (car (car ts)))
               (parents (cdr (car ts)))
               (names (apply string-append
                             (map (lambda (p)
                                    (string-append " '" p))
                                  parents))))
          (loop (cdr ts)
                (cons (string-append "(define-abbrev-table '"
                                     tname " '() #f '(:parents '(" names
                                     ")))\n")
                      out))))))

;; The whole abbrev file: parents declarations, then one form per entry.
;; Entries with anonymous hooks/predicates become ;; comments (see above).
(define (abbrev--serialize)
  (let loop ((ts (hash->list *abbrev-tables*)) (out '()))
    (if (null? ts)
        (string-append (abbrev--parents-forms)
                       (apply string-append (reverse out)))
        (let* ((tname (car (car ts)))
               (entries (hash->list (cdr (car ts))))
               (forms (let inner ((es entries) (acc '()))
                        (if (null? es)
                            (reverse acc)
                            (let ((name (car (car es)))
                                  (entry (cdr (car es))))
                              (let ((form (abbrev--entry-form tname name entry)))
                                (inner (cdr es)
                                       (cons (if form
                                                 (string-append form "\n")
                                                 (if (cdr (assoc 'system entry))
                                                     (string-append ";; system abbrev (not saved): "
                                                                    tname " " name "\n")
                                                     (string-append ";; not saved (anonymous procedure): "
                                                                    tname " " name "\n")))
                                             acc))))))))
          (loop (cdr ts) (append forms out))))))

;; Silent internal saver — never messages (the 'silent contract). When the
;; last savable abbrev is removed, `abbrev--serialize` returns only ;;
;; comments (or ""), so a `(string-contains? s "(define-abbrev")` check alone
;; would skip the write and leave the old file on disk — the removals would
;; come back at the next startup via `(read-abbrev-file)`. So: write when
;; there is something savable, and ALSO when the file already exists, even if
;; the serialization is only ;; comments. A file is never created for a
;; comment-only state.
(define (abbrev--save)
  (when *save-abbrevs*
    (let ((s (abbrev--serialize)))
      (when (or (string-contains? s "(define-abbrev")
                (file-exists? *abbrev-file-name*))
        (write-file *abbrev-file-name* s)))))

;; User-facing explicit commands.
(define (write-abbrev-file . file)
  (write-file (if (null? file) *abbrev-file-name* (car file))
              (abbrev--serialize)))

;; (read-abbrev-file [path]) — the file is Scheme data, so reading is loading.
(define (read-abbrev-file . file)
  (load (if (null? file) *abbrev-file-name* (car file))))

(define (set-abbrev-file-name path) (set! *abbrev-file-name* path))
(define (set-save-abbrevs val) (set! *save-abbrevs* val))

;; after-init-hook: the init phase (bundled scripts + init.scm) is over —
;; defines from here on are user abbrevs — and the saved abbrev file is read
;; back, Emacs's abbrev_defs style. Reading replaces entries (hash-insert
;; semantics), so re-loading never duplicates; init-time defines were marked
;; :system, so they don't appear in the file in the first place.
(define (abbrev--after-init)
  (set! *abbrev--init-phase* #f)
  (when (file-exists? *abbrev-file-name*)
    (read-abbrev-file)))

(add-hook "kill-emacs-hook" "abbrev--save")
(add-hook "after-init-hook" "abbrev--after-init")

;; Default location; init.scm can override.
(set! *abbrev-file-name*
      (string-append (getenv "HOME") "/.config/macros/abbrevs.scm"))

(register-command 'write-abbrev-file)
(register-command 'read-abbrev-file)
