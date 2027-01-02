;; requires: core folding bookmarks narrow

;; org.scm — Org mode, implemented entirely in Scheme on the editor primitives.
;;
;; Five layers, each independently useful:
;;   1. fontification + heading visibility cycling (TAB / S-TAB)
;;   2. structure editing — TODO/tags/priority cycling, promote/demote, move
;;      subtree, insert heading, toggle checkbox
;;   3. an Org AST parser (`org-parse`) that both export and agenda consume
;;   4. agenda + capture across a set of .org files
;;   5. tables (align) + babel (execute source blocks)
;;
;; A `.org` file activates Org mode via `find-file-hook` (it calls
;; `set-major-mode`, so the `org-mode` keymap below takes effect). Fontification
;; paints the shared overlay-face layer (like rainbow-delimiters); rainbow skips
;; .org buffers so the two don't fight over that layer.

;; ===========================================================================
;; Faces
;; ===========================================================================
;; Heading levels cycle through this palette (1-based, wraps at 8).
(define *org-level-colors*
  (list "#8ec07c" "#83a598" "#d3869b" "#fabd2f" "#fe8019" "#b8bb26" "#fb4934" "#458588"))

(define (org--register-level-faces)
  (let loop ((cs *org-level-colors*) (i 1))
    (when (not (null? cs))
      (set-face (string-append "org-level-" (number->string i)) (car cs))
      (loop (cdr cs) (+ i 1)))))
(org--register-level-faces)

(set-face "org-todo" "#fb4934")
(set-face "org-done" "#8ec07c")
(set-face "org-tag" "#83a598")
(set-face "org-priority" "#d3869b")
(set-face "org-meta" "#928374")
(set-face "org-drawer" "#665c54")
(set-face "org-block" "#bdae93")
(set-face "org-table" "#83a598")
(set-face "org-link" "#458588")
(set-face "org-date" "#b16286")
(set-face "org-bold" "#ebdbb2")
(set-face "org-italic" "#d5c4a1")
(set-face "org-verbatim" "#b8bb26")
(set-face "org-code" "#b8bb26")
(set-face "org-checkbox" "#fabd2f")
(set-face "org-checkbox-done" "#8ec07c")
(set-face "org-strike" "#928374")
(set-face "org-underline" "#83a598")
(set-face "org-footnote" "#d3869b")

;; The TODO keyword vocabulary, and the order C-c C-t rotates through it. Like
;; Emacs `org-todo-keywords`, every keyword here is part of the cycle, so active
;; states come first and "done" states last (DONE/CANCELLED — see below). The
;; cycle is nothing → each of these → each custom keyword → nothing. Trim or
;; reorder this list from init.scm to shape the cycle.
(define *org-todo-keywords*
  (list "TODO" "NEXT" "WAITING" "DOING" "HOLD" "DONE" "CANCELLED"))
;; Keywords that count as closed (green face, treated as done in the agenda).
(define *org-done-keywords* (list "DONE" "CANCELLED"))

;; Custom heading keywords: a user-defined array of labels, appended to the
;; C-c C-t cycle after the TODO vocabulary above. Empty by default — the
;; built-in ships no labels; define your own from init.scm. Each is recognized
;; on a headline like a TODO word but carries NO color of its own (it renders in
;; the heading title color) unless one is set in *org-custom-keyword-colors*.
;; A typical init.scm:
;;   (set! *org-custom-keywords* (list "BUG" "FEATURE" "IDEA"))
;;   (set! *org-custom-keyword-colors*               ; optional per-label colors
;;     (list (cons "BUG" "#fb4934") (cons "FEATURE" "#83a598")))
;;   (org--register-custom-keyword-faces)            ; apply the colors
;; They join the C-c C-t rotation automatically; bind a key only if you also
;; want to jump straight to one, e.g.
;;   (define (org-toggle-bug) (org-set-keyword "BUG"))
;;   (define-key "org-mode" "ctrl-c ctrl-b" "org-toggle-bug")
;;   (register-command "org-toggle-bug")
(define *org-custom-keywords* '())
(define (org-set-custom-keywords! kws) (set! *org-custom-keywords* kws))

;; Per-keyword colors: an alist (LABEL . "#rrggbb"). Empty by default, so every
;; custom keyword inherits the title color. Set from init.scm, then call
;; `org--register-custom-keyword-faces` to apply.
(define *org-custom-keyword-colors* '())
(define (org-set-custom-keyword-colors! colors)
  (set! *org-custom-keyword-colors* colors)
  (org--register-custom-keyword-faces))

;; The face name carrying a custom keyword's color (e.g. "org-kw-BUG").
(define (org--keyword-face-name kw) (string-append "org-kw-" kw))

(define (org--custom-keyword? kw) (and (member kw *org-custom-keywords*) #t))

;; The user-defined color for `kw`, or #f if none is set (⇒ inherit the title).
(define (org--keyword-color kw)
  (let loop ((es *org-custom-keyword-colors*))
    (cond ((null? es) #f)
          ((equal? (car (car es)) kw) (cdr (car es)))
          (else (loop (cdr es))))))

;; Recognized on a headline: a TODO word or any custom keyword.
(define (org--known-keyword? kw)
  (or (member kw *org-todo-keywords*) (org--custom-keyword? kw)))

;; Register (or refresh) one face per *colored* custom keyword. Call again after
;; re-setting *org-custom-keyword-colors* to apply new colors.
(define (org--register-custom-keyword-faces)
  (for-each (lambda (e) (set-face (org--keyword-face-name (car e)) (cdr e)))
            *org-custom-keyword-colors*))
(org--register-custom-keyword-faces)

;; Collapse the leading stars on every headline from display (the text stays in
;; the buffer), so a heading shows only its colored title — all stars hidden, not
;; just the all-but-one of Emacs's `org-hide-leading-stars`. Disable from init.scm
;; with
;;   (set! *org-hide-leading-stars* #f)  ; then M-x org-mode, or reopen the file
(define *org-hide-leading-stars* #t)
(set! *org-hide-leading-stars* *org-hide-leading-stars*)  ; mutated in org.scm; keep Steel from constant-folding

;; Virtual indentation (Emacs `org-indent-mode`): indent each heading by its depth
;; and the body text beneath it one level further, all display-only — no spaces
;; are written to the buffer, so there is nothing for the cursor to step through.
;; A heading of level L is indented (L-1)*per-level columns and its body L*per.
(define *org-indent* #t)
(set! *org-indent* *org-indent*)  ; mutated in org.scm; keep Steel from constant-folding
(define *org-indent-per-level* 4)

;; ===========================================================================
;; Tiny utilities
;; ===========================================================================
;; The generic byte/string helpers (char-bytes, byte-drop, byte-take,
;; string-trim, string-concat, string-repeat) live in core.scm.

;; Pad `s` with spaces to `w` display columns (`string-width`, so wide CJK /
;; emoji characters count as 2 columns and combining marks as 0).
(define (org--pad s w)
  (let ((gap (- w (string-width s))))
    (if (> gap 0) (string-append s (string-repeat " " gap)) s)))

;; Inclusive sublist `lines[a..b]`, clamped; '() when the range is empty.
(define (org--slice lines a b)
  (let ((a (max 0 a)))
    (if (> a b) '() (list-slice lines a (+ b 1)))))

;; ===========================================================================
;; Line predicates (pure; operate on a single line of text)
;; ===========================================================================
;; Heading depth (number of leading stars) if `line` is a headline, else #f.
(define (org--heading-level line)
  (let ((caps (regexp-captures "^(\\*+)([ \t]|$)" line)))
    (if (null? caps) #f (string-length (nth caps 1)))))

(define (org--block-begin? line) (>= (string-match "^[ \t]*#\\+[bB][eE][gG][iI][nN]_" line) 0))
(define (org--block-end? line)   (>= (string-match "^[ \t]*#\\+[eE][nN][dD]_" line) 0))
(define (org--keyword-line? line) (>= (string-match "^[ \t]*#\\+[A-Za-z_]+:" line) 0))
(define (org--comment-line? line) (>= (string-match "^[ \t]*#[ \t]" line) 0))
(define (org--drawer-line? line)  (>= (string-match "^[ \t]*:[A-Za-z]+:[ \t]*$" line) 0))
(define (org--table-line? line)   (>= (string-match "^[ \t]*\\|" line) 0))
(define (org--ulist-line? line)   (>= (string-match "^[ \t]*[-+][ \t]+" line) 0))
(define (org--olist-line? line)   (>= (string-match "^[ \t]*[0-9]+[.)][ \t]+" line) 0))
(define (org--hr-line? line)      (>= (string-match "^[ \t]*-----+[ \t]*$" line) 0))

;; A separator row in a table (|---+---|): a table line of only |-+:space.
(define (org--table-sep? line)
  (and (org--table-line? line)
       (>= (string-match "^[ \t]*\\|[-+:| \t]*$" line) 0)
       (>= (string-match "-" line) 0)))

;; The language token of a `#+begin_src LANG …` line, or "".
(define (org--block-lang line)
  (let ((c (regexp-captures "[bB][eE][gG][iI][nN]_[sS][rR][cC][ \t]+([A-Za-z0-9_+-]+)" line)))
    (if (null? c) "" (nth c 1))))

;; ===========================================================================
;; Buffer line / offset helpers (operate on the active buffer)
;; ===========================================================================
(define (org--lines) (buffer-lines))

;; Lines-list variants: loops should split the buffer ONCE via (org--lines) and
;; thread the list through these, not call the one-shot helpers per iteration
;; (each of those re-splits the whole buffer — O(lines^2) in a loop).
(define (org--line-text-in lines i)
  (if (< i (length lines)) (nth lines i) ""))

;; One-shot helpers for single lookups.
(define (org--line-text i) (org--line-text-in (org--lines) i))

;; Byte offset of the start of line `i` (core's lines-byte-offset over a fresh
;; split — single lookups only).
(define (org--line-start i) (lines-byte-offset (org--lines) i))

;; Replace the whole buffer — `buffer-size`, not `point-max`, so a narrowed
;; buffer is rewritten whole too (the editor keeps the narrowing around the
;; part that really changed).
(define (org--replace-all text) (replace-region 0 (buffer-size) text))

;; Byte length of the longest common prefix of strings `a` and `b` (compared by
;; character, so the count never splits a multibyte character).
(define (org--common-prefix-bytes a b)
  (let loop ((x (string->list a)) (y (string->list b)) (n 0))
    (if (and (pair? x) (pair? y) (equal? (car x) (car y)))
        (loop (cdr x) (cdr y) (+ n (char-bytes (car x))))
        n)))
(define (org--common-suffix-bytes a b)
  (org--common-prefix-bytes (list->string (reverse (string->list a)))
                            (list->string (reverse (string->list b)))))

;; Where point `p` belongs after bytes [start, end) holding `old` become `new`.
;; Before the edit (or at a pure insertion's spot) it holds still; after it, it
;; shifts by the size change. Inside a one-line edit it stays on the same
;; character — the common prefix holds still, the common suffix moves with the
;; end (C-c C-t on `** Child` keeps point on its letter). Inside a multi-line
;; rewrite (table align) it keeps its line and column.
(define (org--point-after-edit p start end old new)
  (let ((oldlen (- end start)) (newlen (utf8-length new)))
    (cond
      ((or (< p start) (and (= start end) (= p start))) p)
      ((>= p end) (+ p (- newlen oldlen)))
      ((< (string-match "\n" old) 0)
       (let* ((pre (org--common-prefix-bytes old new))
              (suf (min (org--common-suffix-bytes old new)
                        (- (min oldlen newlen) pre)))
              (rel (- p start)))
         (cond ((<= rel pre) p)
               ((>= rel (- oldlen suf)) (+ start (- newlen (- oldlen rel))))
               (else (+ start (- newlen suf))))))
      (else
       (let* ((before (split-many (byte-take old (- p start)) "\n"))
              (row (- (length before) 1))
              (col (utf8-length (last before)))
              (nls (split-many new "\n"))
              (r (min row (- (length nls) 1))))
         (+ start (lines-byte-offset nls r) (min col (utf8-length (nth nls r)))))))))

;; Replace bytes [start, end) (currently `old`) with `new`, keeping point where
;; it was relative to the text. A bare replace-region leaves the cursor at the
;; END of the replacement, so every line edit (C-c C-t, tags, a checkbox, a
;; planning line) would otherwise yank the cursor to the end of the line.
(define (org--edit-keeping-point start end old new)
  (let ((p (point)))
    (replace-region start end new)
    (goto-char (org--point-after-edit p start end old new))))

(define (org--replace-line i newtext)
  (let* ((line (org--line-text i))
         (start (org--line-start i)))
    (org--edit-keeping-point start (+ start (utf8-length line)) line newtext)))

;; Replace the byte range covering lines [start..end] (inclusive) with the
;; joined `new-lines`.
(define (org--replace-line-range start end new-lines)
  (let* ((ls (org--lines))
         (sb (org--line-start start))
         (eb (+ (org--line-start end) (utf8-length (nth ls end)))))
    (org--edit-keeping-point sb eb (join-lines (org--slice ls start end)) (join-lines new-lines))))

;; ===========================================================================
;; Heading-component parsing
;; ===========================================================================
;; The headline tag/priority syntax, shared by every parser and by the
;; fontifier (which needs the regex itself for byte offsets).
(define org--tag-chars "[A-Za-z0-9_@#%:]+")
(define org--tag-re (string-append ":(" org--tag-chars "):[ \t]*$"))          ; capture w/o colons
(define org--tags-capture-re (string-append "(:" org--tag-chars ":)[ \t]*$")) ; capture with colons
(define org--tag-strip-re (string-append "[ \t]*:" org--tag-chars ":[ \t]*$"))
(define org--priority-re "\\[#[A-Z]\\]")

;; The first whitespace-delimited token of `s` if it is a known TODO keyword.
;; A keyword may carry digits, `_` and `-` after its first letter, so custom
;; labels like IN-PROGRESS or P1 are recognized too.
(define (org--leading-keyword s)
  (let ((caps (regexp-captures "^([A-Z][A-Z0-9_-]*)([ \t]|$)" s)))
    (if (and (not (null? caps)) (org--known-keyword? (nth caps 1)))
        (nth caps 1)
        #f)))

(define (org--done-keyword? kw) (and kw (member kw *org-done-keywords*) #t))

;; The headline title with keyword, priority cookie and trailing tags removed.
(define (org--heading-title rest kw)
  (let* ((s (if kw (replace-regexp-in-string (string-append "^" (regexp-quote kw) "(?:[ \t]+|$)") "" rest) rest))
         (s (replace-regexp-in-string "^\\[#[A-Z]\\][ \t]*" "" s))
         (s (replace-regexp-in-string org--tag-strip-re "" s)))
    (string-trim s)))

;; (stars-string rest) where rest is everything after `* `.
(define (org--heading-split line)
  (let ((caps (regexp-captures "^(\\*+)[ \t]*(.*)$" line)))
    (if (null? caps) (list "*" "") (list (nth caps 1) (nth caps 2)))))

;; Decompose a headline into its five components, the ONE parser every consumer
;; shares: (stars kw prio title tags) — stars = the "*"s string; kw = keyword or
;; #f; prio = the bare priority letter or ""; title = the cleaned title; tags =
;; the inner tag string ("a:b") or "".
(define (org--parse-headline line)
  (let* ((sr (org--heading-split line))
         (stars (nth sr 0)) (rest (nth sr 1))
         (kw (org--leading-keyword rest))
         ;; Org only recognizes the cookie right after the keyword (or stars).
         (prio (let ((c (regexp-captures (if kw
                                             (string-append "^" (regexp-quote kw) "[ \t]+\\[#([A-Z])\\]")
                                             "^\\[#([A-Z])\\]")
                                         rest)))
                 (if (null? c) "" (nth c 1))))
         (tags (let ((c (regexp-captures org--tag-re rest)))
                 (if (null? c) "" (nth c 1)))))
    (list stars kw prio (org--heading-title rest kw) tags)))

;; Reassemble a headline from org--parse-headline components (#f / "" parts are
;; omitted). The inverse of org--parse-headline for structure edits.
(define (org--render-headline stars kw prio title tags)
  (string-append stars " "
    (if (or (not kw) (equal? kw "")) "" (string-append kw " "))
    (if (equal? prio "") "" (string-append "[#" prio "] "))
    title
    (if (equal? tags "") "" (string-append " :" tags ":"))))

;; ===========================================================================
;; Layer 1a — fontification
;; ===========================================================================
;; The visited file's path, or the buffer name for a fileless buffer. Name-based
;; checks must use this: a uniquified buffer is named `notes.org<dir>`, which
;; no longer ends in ".org".
(define (org--file-or-name) (buffer-path-or-name))

;; Is the active buffer an Org buffer? (.org file, or explicitly activated.)
(define (org--active?)
  (or (ends-with? (org--file-or-name) ".org")
      (equal? (buffer-local-get "org-active") "t")))

(define (org--level-face n)
  (string-append "org-level-"
                 (number->string (+ 1 (modulo (- n 1) (length *org-level-colors*))))))

;; Fontify span batching: face spans accumulate here and flush as ONE
;; overlay-set-faces call per repaint — a large .org repaint carries thousands
;; of spans, and one FFI call per span dominated it. Emission order is
;; preserved (later spans win where they overlap, e.g. the keyword face on top
;; of the heading's whole-line level face). overlay-hide stays per-call: hides
;; are few (one per heading) and a different primitive.
(define *org--spans* '())
(define (org--span start end face)
  (set! *org--spans* (cons (list start end face) *org--spans*)))
(define (org--flush-spans)
  (overlay-set-faces (reverse *org--spans*))
  (set! *org--spans* '()))

;; Overlay `face` on every match of `pattern` within one line. `lstart` is the
;; line's start byte; `string-match` gives the byte offset of a match inside the
;; line and `regexp-captures` its text (→ byte length), so offsets stay exact
;; across multi-byte content.
(define (org--paint lstart line pattern face)
  (let loop ((base 0) (s line))
    (let ((m (string-match pattern s)))
      (when (>= m 0)
        (let* ((caps (regexp-captures pattern s))
               (whole (if (null? caps) "" (car caps)))
               (wlen (utf8-length whole)))
          (when (> wlen 0)
            (org--span (+ lstart base m) (+ lstart base m wlen) face)
            (let ((consumed (+ m wlen)))
              (loop (+ base consumed) (byte-drop s consumed)))))))))

(define (org--fontify-heading lstart line level)
  (let ((lend (+ lstart (utf8-length line))))
    (org--span lstart lend (org--level-face level))
    ;; Collapse all the leading stars AND the single separator space after them, so
    ;; the title sits exactly at the heading's virtual indent — a level-N heading
    ;; then aligns with the body under a level-(N-1) heading, like org-indent.
    ;; Stars + the space are ASCII (1 byte each); overlay-hide removes them from
    ;; display without touching the buffer. A bare heading (`**` with no title, so
    ;; no separator) hides only the stars, never the newline.
    (when *org-hide-leading-stars*
      (let ((hide (if (> (utf8-length line) level) (+ level 1) level)))
        (overlay-hide lstart (+ lstart hide))))
    ;; Keyword (stars + one space are ASCII, so byte = char here). A custom
    ;; keyword paints in its own color only if the user defined one — otherwise
    ;; it inherits the heading title color (no overlay). DONE-words are green and
    ;; the remaining TODO words share the org-todo red.
    (let* ((rest (substring line (min (+ level 1) (string-length line)) (string-length line)))
           (kw (org--leading-keyword rest)))
      (when kw
        (let ((ks (+ lstart level 1))
              (kw-bytes (utf8-length kw)))
          (cond
            ((org--custom-keyword? kw)
             (when (org--keyword-color kw)
               (org--span ks (+ ks kw-bytes) (org--keyword-face-name kw))))
            ((org--done-keyword? kw)
             (org--span ks (+ ks kw-bytes) "org-done"))
            (else
             (org--span ks (+ ks kw-bytes) "org-todo"))))))
    ;; priority cookie [#A]
    (let ((b (string-match org--priority-re line)))
      (when (>= b 0) (org--span (+ lstart b) (+ lstart b 4) "org-priority")))
    ;; trailing tags
    (let ((c (regexp-captures org--tags-capture-re line)))
      (when (not (null? c))
        (let ((tags (nth c 1)))
          ;; group 0 includes trailing blanks after the tags; measure from it
          (let ((ts (- lend (utf8-length (car c)))))
            (org--span ts (+ ts (utf8-length tags)) "org-tag")))))))

(define (org--fontify-plain lstart line)
  ;; checkbox state
  (let ((b (string-match "\\[[ xX-]\\]" line)))
    (when (and (>= b 0) (>= (string-match "^[ \t]*[-+*][ \t]+\\[[ xX-]\\]" line) 0))
      (let ((mark (substring line (+ b 1) (+ b 2))))
        (org--span (+ lstart b) (+ lstart b 3)
                          (if (equal? (string-upcase mark) "X") "org-checkbox-done" "org-checkbox")))))
  ;; inline emphasis (delimiters cannot span their own delimiter or a newline)
  (org--paint lstart line "\\*[^ \t\n*][^*\n]*\\*" "org-bold")
  (org--paint lstart line "/[^ \t\n/][^/\n]*/" "org-italic")
  (org--paint lstart line "=[^ \t\n=][^=\n]*=" "org-verbatim")
  (org--paint lstart line "~[^ \t\n~][^~\n]*~" "org-code")
  (org--paint lstart line "\\+[^ \t\n+][^+\n]*\\+" "org-strike")
  (org--paint lstart line "_[^ \t\n_][^_\n]*_" "org-underline")
  ;; footnote references [fn:label]
  (org--paint lstart line "\\[fn:[^]\n]*\\]" "org-footnote")
  ;; links [[target]] / [[target][desc]]
  (org--paint lstart line "\\[\\[[^]\n]*\\](\\[[^]\n]*\\])?\\]" "org-link")
  ;; active <…> and inactive [...] timestamps
  (org--paint lstart line "[<\\[][0-9]{4}-[0-9]{2}-[0-9]{2}[^]>\n]*[>\\]]" "org-date"))

;; Fontification, indent, and fold-marker passes each walk every line of the
;; buffer (re-splitting `org--lines` as they go) in interpreted Scheme on the
;; engine thread. On a very large .org file that blocks the engine long enough
;; that M-x and every other Scheme command stop responding, even though cursor
;; movement (handled in Rust) still works. Past a line threshold we skip the
;; auto passes — the Emacs `so-long` move. The mode, fold-style, and keymap are
;; still set, so editing works; only the org face/indent/chevron decoration is
;; dropped. Mirrors folding.scm's *fold-auto-limit* and markdown's guard.
(define *org-fontify-line-limit* 20000)
(define (org--fontify-ok?)
  (and (org--active?) (<= (line-count) *org-fontify-line-limit*)))

;; Repaint the whole buffer's faces. One pass; carries a flag for src-block
;; interiors (which are painted as a literal block, not parsed for emphasis).
;; The guard is captured BEFORE the text is read: this repaint runs debounced on
;; the engine thread while the user may still be typing, and a batch computed
;; against text that has since changed would paint faces/hides/indents at stale
;; byte offsets (every heading below the edit visibly blinks — hidden stars
;; swallow the previous newline, indents jump). If that happens, Rust drops the
;; whole batch and `org--fontify-schedule` re-runs us once typing pauses.
(define (org--fontify)
  (when (org--fontify-ok?)
    (guard-buffer-unchanged "org--fontify-schedule")
    ;; Clear only Org's own faces (and embedded plot faces) so co-resident
    ;; overlays like `spell-error` / `grammar-error` squiggles survive repaints.
    (clear-overlay-faces-with-prefix "org-")
    (clear-overlay-faces-with-prefix "plot-")
    (clear-overlay-hides)   ; clear-overlay-faces no longer clears hides
    (set! *org--spans* '()) ; fresh batch (a prior aborted walk can't leak)
    (let ((all-lines (org--lines)))   ; ONE split, shared with the indent pass
      (let loop ((lines all-lines) (off 0) (insrc #f))
        (when (not (null? lines))
          (let* ((line (car lines))
                 (lend (+ off (utf8-length line)))
                 (lvl (org--heading-level line)))
            ;; Paint this line; each branch yields whether the NEXT line is
            ;; inside a src/example block.
            (loop (cdr lines) (+ lend 1)
                  (cond
                    ((and insrc (org--block-end? line))
                     (org--span off lend "org-meta") #f)
                    (insrc
                     (org--span off lend "org-block") #t)
                    ((org--block-begin? line)
                     (org--span off lend "org-meta")
                     (>= (string-match "_[sS][rR][cC]|_[eE][xX]" line) 0))
                    ((org--block-end? line)
                     (org--span off lend "org-meta") #f)
                    (lvl
                     (org--fontify-heading off line lvl) #f)
                    ((or (org--keyword-line? line) (org--comment-line? line))
                     (org--span off lend "org-meta") #f)
                    ((org--drawer-line? line)
                     (org--span off lend "org-drawer") #f)
                    ((org--table-line? line)
                     (org--span off lend "org-table") #f)
                    (else
                     (let ((cl (org--chart-line line)))
                       (if cl
                           (org--fontify-chart-line off lend cl)
                           (org--fontify-plain off line)))
                     #f))))))
      (org--flush-spans)
      (org--apply-indent all-lines))))

;; Virtual `org-indent-mode` indentation. Walk the lines tracking the enclosing
;; heading level: a heading of level L is indented (L-1)*per-level columns, and
;; every body line beneath it L*per-level (one level deeper, so it sits under the
;; title). Display-only via `set-line-indent`; cleared first so toggling off and
;; edits both refresh cleanly. Takes the caller's already-split lines so the face
;; and indent passes always describe the SAME text (a second `(org--lines)` here
;; could observe a newer snapshot mid-eval while the user types).
(define (org--apply-indent lines)
  (clear-line-indents)
  (when *org-indent*
    (let loop ((lines lines) (i 0) (curlvl 0))
      (when (not (null? lines))
        (let ((lvl (org--heading-level (car lines))))
          (if lvl
              (begin
                (when (> lvl 1) (set-line-indent i (* (- lvl 1) *org-indent-per-level*)))
                (loop (cdr lines) (+ i 1) lvl))
              (begin
                (when (> curlvl 0) (set-line-indent i (* curlvl *org-indent-per-level*)))
                (loop (cdr lines) (+ i 1) curlvl))))))))

;; Debounced live refresh (core's make-debounce): each edit schedules a timer;
;; only the last to fire repaints.
(define org--fontify-debounce
  (make-debounce "org-fontify" 200
                 (lambda () (when (org--active?) (org--fontify)))))
(define (org--fontify-schedule)
  (when (org--fontify-ok?) (org--fontify-debounce)))

;; ===========================================================================
;; Layer 1b — visibility cycling (folding)
;; ===========================================================================
;; All headlines in the active buffer as (line-index level), in document order.
(define (org--headings)
  (let loop ((lines (org--lines)) (i 0) (acc '()))
    (if (null? lines)
        (reverse acc)
        (let ((lvl (org--heading-level (car lines))))
          (loop (cdr lines) (+ i 1) (if lvl (cons (list i lvl) acc) acc))))))

(define (org--total-lines) (length (org--lines)))

;; A drawer is `:NAME:` … `:end:` (Emacs `org-drawer`); its body folds away,
;; leaving the `:NAME:` header — the heading fold model, but the range is the
;; lines from the header to its `:end:`. The opener and `:end:` share the
;; `org--drawer-line?` shape, so `:end:` (case-insensitive, like `:END:`) is
;; matched explicitly.
(define (org--drawer-end-line? line)
  (>= (string-match "(?i)^[ \t]*:end:[ \t]*$" line) 0))
(define (org--drawer-opener? line)
  (and (org--drawer-line? line) (not (org--drawer-end-line? line))))

;; Pair each opener with its `:end:` → (open-line . end-line) list, document
;; order. Pure (takes the line list) so the pairing is unit-testable. An opener
;; with no `:end:` yet — a tool drawer still streaming — is dropped, so a fold
;; never swallows the live tail.
(define (org--pair-drawers lines)
  (let loop ((ls lines) (i 0) (open #f) (acc '()))
    (cond
      ((null? ls) (reverse acc))
      ((and open (org--drawer-end-line? (car ls)))
       (loop (cdr ls) (+ i 1) #f (cons (cons open i) acc)))
      ((and (not open) (org--drawer-opener? (car ls)))
       (loop (cdr ls) (+ i 1) i acc))
      (else (loop (cdr ls) (+ i 1) open acc)))))
(define (org--drawers) (org--pair-drawers (org--lines)))
(define (org--drawer-end-of line drawers)
  (let loop ((ds drawers))
    (cond ((null? ds) #f)
          ((= (car (car ds)) line) (cdr (car ds)))
          (else (loop (cdr ds))))))

(define (org--find-heading headings line)
  (cond ((null? headings) #f)
        ((= (car (car headings)) line) (car headings))
        (else (org--find-heading (cdr headings) line))))

(define (org--next-heading-from headings line)
  (cond ((null? headings) #f)
        ((>= (car (car headings)) line) (car headings))
        (else (org--next-heading-from (cdr headings) line))))

;; Number of content lines in `lines`, excluding the single trailing "" sentinel
;; produced by splitting a buffer/file that ends with a newline. Structural
;; subtree edits (move, refile, capture, archive, insert-heading) pass this as
;; `total` to `org--subtree-end` so the trailing newline stays at EOF instead of
;; travelling inside the last subtree.
(define (org--content-line-count lines)
  (let ((n (length lines)))
    (if (and (> n 1) (equal? (nth lines (- n 1)) "")) (- n 1) n)))

;; Last line of the subtree rooted at line `start` (level `lvl`) in a raw
;; `lines` list — the on-disk twin of org--subtree-end below, shared by refile
;; and capture, which walk files that aren't the active buffer.
(define (org--subtree-end-in lines start lvl)
  (let ((n (org--content-line-count lines)))
    (let loop ((i (+ start 1)))
      (cond ((>= i n) (- n 1))
            ((let ((l (org--heading-level (nth lines i)))) (and l (<= l lvl))) (- i 1))
            (else (loop (+ i 1)))))))

;; Last body line of the subtree rooted at headline `H` (level `L`): one line
;; before the next headline of level ≤ L, else the last line.
(define (org--subtree-end H L headings total)
  (let loop ((hs headings))
    (cond ((null? hs) (- total 1))
          ((and (> (car (car hs)) H) (<= (nth (car hs) 1) L)) (- (car (car hs)) 1))
          (else (loop (cdr hs))))))

;; Per-buffer local fold state: per buffer, a list of (heading-line . state),
;; state ∈ 'folded | 'children. A heading absent from the list is 'subtree (fully
;; shown). This drives the three-state TAB cycle (subtree→folded→children→…).
;; Each folded line's text anchor is kept too, so the line numbers can be
;; relocated when edits above them shift the buffer (make-fold-store, folding.scm).
(define *org-fold-store* (make-fold-store car (lambda (p n) (cons n (cdr p)))))
(define (org--fold-state-get) (fold-store-get *org-fold-store*))
(define (org--fold-state-set v) (fold-store-set *org-fold-store* v))
;; Relocate every recorded fold to its heading/drawer's current line (dropping
;; ones whose line is gone), so a toggle never re-folds a stale line number.
(define (org--fold-state-resync) (fold-store-resync *org-fold-store*))
(define (org--heading-state H)
  (let loop ((ps (org--fold-state-get)))
    (cond ((null? ps) 'subtree)
          ((= (car (car ps)) H) (cdr (car ps)))
          (else (loop (cdr ps))))))
(define (org--set-heading-state H st)
  (let ((rest (filter (lambda (p) (not (= (car p) H))) (org--fold-state-get))))
    (org--fold-state-set (if (eq? st 'subtree) rest (cons (cons H st) rest)))))

;; Next local-cycle state for a heading, given its current state and whether it
;; has sub-headings. A childless heading renders 'children identically to 'folded
;; (see org--fold-ranges-for), so it skips that no-op step and toggles
;; folded↔subtree — a collapsed leaf expands in one TAB, not two.
(define (org--cycle-next state has-kids)
  (cond ((eq? state 'subtree) 'folded)
        ((eq? state 'folded) (if has-kids 'children 'subtree))
        (else 'subtree)))

;; Smallest heading level among the descendants in subtree (H, E], or #f.
(define (org--min-child-level headings H E)
  (let loop ((hs headings) (m #f))
    (cond ((null? hs) m)
          ((and (> (car (car hs)) H) (<= (car (car hs)) E))
           (loop (cdr hs) (if m (min m (nth (car hs) 1)) (nth (car hs) 1))))
          (else (loop (cdr hs) m)))))

;; The direct child heading lines of H (the shallowest descendant level).
(define (org--direct-children headings H E)
  (let ((ml (org--min-child-level headings H E)))
    (if (not ml) '()
        (let loop ((hs headings) (acc '()))
          (cond ((null? hs) (reverse acc))
                ((and (> (car (car hs)) H) (<= (car (car hs)) E) (= (nth (car hs) 1) ml))
                 (loop (cdr hs) (cons (car (car hs)) acc)))
                (else (loop (cdr hs) acc)))))))

;; Inclusive (start . end) line ranges to hide for heading H in `state`. Pure, so
;; the visibility logic is unit-testable independently of the fold primitives.
(define (org--fold-ranges-for headings total H state)
  (let* ((entry (org--find-heading headings H))
         (L (nth entry 1))
         (E (org--subtree-end H L headings total)))
    (cond
      ((<= E H) '())                                   ; nothing under the heading
      ((eq? state 'folded) (list (cons (+ H 1) E)))    ; hide the whole subtree
      ((eq? state 'children)
       (let ((kids (org--direct-children headings H E)))
         (if (null? kids)
             (list (cons (+ H 1) E))                   ; no children ⇒ same as folded
             (let* ((first (car kids))
                    (body (if (> first (+ H 1)) (list (cons (+ H 1) (- first 1))) '())))
               (append body
                 (map (lambda (C)
                        (cons (+ C 1)
                              (org--subtree-end C (nth (org--find-heading headings C) 1)
                                                headings total)))
                      kids))))))
      (else '()))))

;; Re-derive folds from the per-heading state (the only fold primitives are
;; fold-lines / unfold-all, so we clear and re-apply).
(define (org--reapply-folds)
  (unfold-all)
  (let ((headings (org--headings)) (drawers (org--drawers)) (total (org--total-lines)))
    (for-each
     (lambda (pair)
       (let ((line (car pair)) (st (cdr pair)))
         (cond
           ((org--find-heading headings line)
            (for-each (lambda (r)
                        (when (>= (cdr r) (car r)) (fold-lines (car r) (+ (cdr r) 1))))
                      (org--fold-ranges-for headings total line st)))
           ;; A folded drawer: hide its body and `:end:` line, keep the header.
           (else
            (let ((end (and (eq? st 'folded) (org--drawer-end-of line drawers))))
              (when end (fold-lines (+ line 1) (+ end 1))))))))
     (org--fold-state-get))))

;; Paint a gutter chevron on every headline (down = expanded, right = folded),
;; so the fold can be toggled by clicking the chevron as well as with TAB.
(define (org--refresh-fold-markers)
  (org--fold-state-resync)
  (clear-fold-markers)
  (for-each (lambda (h)
              (set-fold-marker (car h)
                               (not (eq? (org--heading-state (car h)) 'folded))))
            (org--headings))
  ;; Drawer openers fold too (binary: open or folded), so chevron them as well.
  (for-each (lambda (d)
              (set-fold-marker (car d)
                               (not (eq? (org--heading-state (car d)) 'folded))))
            (org--drawers)))

;; Toggle the fold of the heading on `line` — the chevron click entry point (a
;; click can't move point first, so this takes an explicit line rather than
;; reading point like `org-cycle`). Unlike TAB's three-state cycle, a chevron is
;; a binary affordance: collapse a shown subtree, or fully expand a folded one —
;; so the arrow always matches what's actually visible (no "open arrow but body
;; still hidden" `children` state).
(define (org-fold-toggle-at-line line)
  (org--fold-state-resync)
  (when (or (org--heading-level (org--line-text line))
            (org--drawer-opener? (org--line-text line)))
    (let ((next (if (eq? (org--heading-state line) 'folded) 'subtree 'folded)))
      (org--set-heading-state line next)
      (org--reapply-folds)
      (org--refresh-fold-markers))))

;; Route chevron clicks in Org buffers (fold-style "org") to the headline toggle.
(fold-register-style "org" org-fold-toggle-at-line)

;; Fold every drawer in the current buffer (collapse each to its `:NAME:` header)
;; and repaint the chevrons. Used by agent-shell to tuck a finished turn's tool
;; activity away. A drawer the user later expands (TAB) is removed from the fold
;; state, so it re-folds only if this runs again.
(define (org-fold-all-drawers)
  (org--fold-state-resync)
  (for-each (lambda (d) (org--set-heading-state (car d) 'folded)) (org--drawers))
  (org--reapply-folds)
  (org--refresh-fold-markers))

;; TAB — on a headline, cycle local visibility subtree→folded→children→subtree
;; (like Emacs); inside a src block, indent the code; in plain body do nothing
;; (Emacs never inserts a tab at point there — it would just shove the line right).
(define-command (org-cycle)
  (org--fold-state-resync)
  (let* ((L (buffer-line)) (line (org--line-text L)))
    (cond
      ((org--heading-level line)
       (let* ((headings (org--headings))
              (total (org--total-lines))
              (lvl (nth (org--find-heading headings L) 1))
              (E (org--subtree-end L lvl headings total))
              (has-kids (not (null? (org--direct-children headings L E))))
              (next (org--cycle-next (org--heading-state L) has-kids)))
         (org--set-heading-state L next)
         (org--reapply-folds)
         (org--refresh-fold-markers)
         (message (cond ((eq? next 'folded) "Org: folded")
                        ((eq? next 'children) "Org: children")
                        (else "Org: subtree")))))
      ((org--drawer-opener? line)
       (let ((next (if (eq? (org--heading-state L) 'folded) 'subtree 'folded)))
         (org--set-heading-state L next)
         (org--reapply-folds)
         (org--refresh-fold-markers)
         (message (if (eq? next 'folded) "Org: drawer folded" "Org: drawer open"))))
      ((org--src-block-bounds L) (indent-for-tab-command))
      (else #f))))

(define *org-global-state* '())
(define (org--global-state) (buffer-state-get *org-global-state* "showall"))
(define (org--set-global-state s)
  (set! *org-global-state* (buffer-state-set *org-global-state* s)))

;; Show only top-level headlines (fold every level-1 subtree). Routed through the
;; per-heading state so a following local TAB expands one heading and leaves the
;; rest folded, like Emacs.
(define (org--show-overview)
  (org--fold-state-set
   (map (lambda (h) (cons (car h) 'folded))
        (filter (lambda (h) (= (nth h 1) 1)) (org--headings))))
  (org--reapply-folds))

;; Show all headlines, hide all body text (fold the gap between each headline
;; and the next).
(define (org--show-contents)
  (org--fold-state-set '()) (unfold-all)
  (let ((headings (org--headings)) (total (org--total-lines)))
    (let loop ((hs headings))
      (when (not (null? hs))
        (let* ((h (car hs))
               (next-line (if (null? (cdr hs)) total (car (car (cdr hs)))))
               (body-start (+ (car h) 1)))
          (when (> next-line body-start) (fold-lines body-start next-line))
          (loop (cdr hs)))))))

;; S-TAB — rotate the whole buffer: overview → contents → show-all.
(define-command (org-global-cycle)
  (let ((next (cond ((equal? (org--global-state) "showall") "overview")
                    ((equal? (org--global-state) "overview") "contents")
                    (else "showall"))))
    (org--set-global-state next)
    (cond ((equal? next "overview") (org--show-overview))
          ((equal? next "contents") (org--show-contents))
          (else (org--fold-state-set '()) (unfold-all)))
    (org--refresh-fold-markers)
    (message (string-append "Org global: " next))))

;; ===========================================================================
;; Layer 2 — structure editing
;; ===========================================================================
;; The headline line at point, or the nearest one above, or #f.
(define (org--heading-line-at-point)
  (let ((lines (org--lines)) (L (buffer-line)))
    (if (org--heading-level (org--line-text-in lines L))
        L
        (let loop ((i (- L 1)))
          (cond ((< i 0) #f)
                ((org--heading-level (org--line-text-in lines i)) i)
                (else (loop (- i 1))))))))

;; The keyword on the heading at point, or #f (a public accessor, so configs
;; need not reach into the org--* internals to read it).
(define (org-keyword-at-point)
  (let ((H (org--heading-line-at-point)))
    (if H (nth (org--parse-headline (org--line-text H)) 1) #f)))

;; The full ordered cycle C-c C-t rotates through: the TODO vocabulary followed
;; by the user's custom keywords. Like Emacs `org-todo-keywords`, every keyword
;; that is recognized is part of the rotation.
(define (org--cycle-keywords) (append *org-todo-keywords* *org-custom-keywords*))

;; The keyword following `cur` in `seq`, Emacs-style: #f (none) → first entry;
;; the last entry → "" (clear); otherwise the next entry. A `cur` not in `seq`
;; restarts the cycle at the first entry.
(define (org--next-keyword cur seq)
  (cond ((null? seq) "")
        ((not cur) (car seq))
        (else
         (let loop ((ls seq))
           (cond ((null? ls) (car seq))
                 ((equal? (car ls) cur) (if (null? (cdr ls)) "" (car (cdr ls))))
                 (else (loop (cdr ls))))))))

;; Rewrite heading H to carry keyword `kw` ("" clears it), preserving the
;; priority cookie and trailing tags. Shared by org-todo and org-set-keyword.
(define (org--apply-keyword H kw)
  (let ((h (org--parse-headline (org--line-text H))))
    (org--replace-line H
      (org--render-headline (nth h 0) kw (nth h 2) (nth h 3) (nth h 4)))))

;; C-c C-t — rotate the headline at point through the full keyword cycle
;; (nothing → each TODO/custom keyword → nothing).
(define-command (org-todo)
  (let ((H (org--heading-line-at-point)))
    (if (not H)
        (message "Not on a heading")
        (let ((next (org--next-keyword (org-keyword-at-point) (org--cycle-keywords))))
          ;; Marking a repeating task DONE shifts its planning stamps to the next
          ;; occurrence and resets the keyword instead (Emacs `org-todo-repeat`).
          (if (and (org--done-keyword? next) (org--has-repeater? H))
              (org--repeat-task H)
              (org--apply-keyword H next))))))

;; Set a specific keyword on the headline at point, or clear it if that same
;; keyword is already there (so a binding toggles it). Unlike org-todo's rotate,
;; this jumps straight to one keyword — handy for direct per-label bindings.
(define (org-set-keyword kw)
  (let ((H (org--heading-line-at-point)))
    (if H
        (org--apply-keyword H (if (equal? (org-keyword-at-point) kw) "" kw))
        (message "Not on a heading"))))

;; C-c C-n / C-c C-p — next/previous VISIBLE heading (Emacs
;; `org-next-visible-heading' / `org-previous-visible-heading'): move between
;; headlines the way the folds currently display them, skipping headlines
;; hidden inside a folded subtree (`folded` state hides everything below the
;; heading; `children` hides the grandchildren bodies too) or a folded drawer.
;; Visibility is derived from the same per-heading state TAB maintains, so
;; what these commands skip matches what is actually on screen.
(define (org--hidden-intervals)
  (org--fold-state-resync)
  (let ((headings (org--headings)) (drawers (org--drawers)) (total (org--total-lines)))
    (apply append
           (map (lambda (p)
                  (let ((line (car p)) (st (cdr p)))
                    (if (org--find-heading headings line)
                        (org--fold-ranges-for headings total line st)
                        (let ((end (and (eq? st 'folded) (org--drawer-end-of line drawers))))
                          (if end (list (cons (+ line 1) end)) '())))))
                (org--fold-state-get)))))
(define (org--line-hidden? intervals line)
  (let loop ((ivs intervals))
    (cond ((null? ivs) #f)
          ((and (>= line (car (car ivs))) (<= line (cdr (car ivs)))) #t)
          (else (loop (cdr ivs))))))

(define-command (org-next-visible-heading)
  (let* ((ivs (org--hidden-intervals))
         ;; `next` is the bare 0-based line number of the target heading.
         (next (let loop ((hs (org--headings)))
                 (cond ((null? hs) #f)
                       ((and (> (car (car hs)) (buffer-line))
                             (not (org--line-hidden? ivs (car (car hs)))))
                        (car (car hs)))
                       (else (loop (cdr hs)))))))
    (if next
        (goto-line next)
        (message "No next heading"))))
(define-command (org-previous-visible-heading)
  (let* ((ivs (org--hidden-intervals))
         (prev (let loop ((hs (org--headings)) (best #f))
                 (cond ((null? hs) best)
                       ((and (< (car (car hs)) (buffer-line))
                             (not (org--line-hidden? ivs (car (car hs)))))
                        (loop (cdr hs) (car (car hs))))
                       (else (loop (cdr hs) best))))))
    (if prev
        (goto-line prev)
        (message "No previous heading"))))

;; M-right — demote (one deeper): add a star.
(define-command (org-demote)
  (let ((H (org--heading-line-at-point)))
    (when H (org--replace-line H (string-append "*" (org--line-text H))))))

;; M-left — promote (one shallower): remove a star.
(define-command (org-promote)
  (let ((H (org--heading-line-at-point)))
    (when H
      (let ((line (org--line-text H)))
        (if (>= (string-match "^\\*\\*" line) 0)
            (org--replace-line H (substring line 1 (string-length line)))
            (message "Already at top level"))))))

;; M-RET — insert a sibling headline just after the current subtree.
(define-command (org-insert-heading)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((H (org--heading-line-at-point))
             (lines (org--lines)) (headings (org--headings))
             (ctotal (org--content-line-count lines))
             (lvl (if H (nth (org--find-heading headings H) 1) 1))
             (end (if H (org--subtree-end H lvl headings ctotal) (buffer-line)))
             (pos (+ (lines-byte-offset lines end) (utf8-length (org--line-text-in lines end))))
             (stars (string-repeat "*" lvl)))
        (insert-at pos (string-append "\n" stars " "))
        (goto-char (+ pos 1 (string-length stars) 1)))))

;; C-x n s — narrow the buffer to the subtree at point, from its headline
;; to the next headline of the same or a higher level (Emacs
;; `org-narrow-to-subtree`). C-x n w widens again.
(define-command (org-narrow-to-subtree)
  (let ((H (org--heading-line-at-point)))
    (if (not H)
        (message "Before first headline")
        (let* ((lines (org--lines)) (headings (org--headings)) (total (length lines))
               (lvl (nth (org--find-heading headings H) 1))
               (end (org--subtree-end H lvl headings total)))
          (narrow-to-region (lines-byte-offset lines H)
                            (if (< (+ end 1) total)
                                (lines-byte-offset lines (+ end 1))
                                (buffer-size)))))))

;; M-down — move the subtree at point below its next sibling.
(define-command (org-move-subtree-down)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((H (org--heading-line-at-point)))
        (when H
          (let* ((lines (org--lines)) (headings (org--headings))
                 (total (length lines)) (ctotal (org--content-line-count lines))
                 (lvl (nth (org--find-heading headings H) 1))
                 (end (org--subtree-end H lvl headings ctotal))
                 (next (org--next-heading-from headings (+ end 1))))
            ;; Only a true sibling (same level) — a shallower heading after the
            ;; subtree is the parent's next sibling, not ours (mirrors
            ;; org--prev-sibling).
            (if (and next (= (nth next 1) lvl))
                (let* ((H2 (car next))
                       (end2 (org--subtree-end H2 (nth next 1) headings ctotal))
                       (blockA (org--slice lines H end))
                       (blockB (org--slice lines (+ end 1) end2))
                       (before (org--slice lines 0 (- H 1)))
                       (after  (org--slice lines (+ end2 1) (- total 1))))
                  (org--replace-all (join-lines (append before blockB blockA after)))
                  (goto-line (+ H (length blockB))))
                (message "No sibling below")))))))

;; M-up — move the subtree at point above its previous sibling.
(define (org--prev-sibling headings H lvl)
  (let loop ((hs headings) (cand #f))
    (cond ((null? hs) (if (and cand (= (nth cand 1) lvl)) cand #f))
          ((>= (car (car hs)) H) (if (and cand (= (nth cand 1) lvl)) cand #f))
          ((<= (nth (car hs) 1) lvl) (loop (cdr hs) (car hs)))
          (else (loop (cdr hs) cand)))))
;; M-up — move the subtree at point above its previous sibling. Done as a direct
;; block swap (not goto + move-down): under the snapshot model a queued goto isn't
;; visible to reads in the same command, so re-reading point would move the wrong
;; subtree the wrong way.
(define-command (org-move-subtree-up)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((H (org--heading-line-at-point)))
        (when H
          (let* ((lines (org--lines)) (headings (org--headings))
                 (total (length lines)) (ctotal (org--content-line-count lines))
                 (lvl (nth (org--find-heading headings H) 1))
                 (prev (org--prev-sibling headings H lvl)))
            (if prev
                (let* ((P (car prev))
                       (endH (org--subtree-end H lvl headings ctotal))
                       (blockP (org--slice lines P (- H 1)))   ; prev sibling's subtree
                       (blockH (org--slice lines H endH))       ; this subtree
                       (before (org--slice lines 0 (- P 1)))
                       (after  (org--slice lines (+ endH 1) (- total 1))))
                  (org--replace-all (join-lines (append before blockH blockP after)))
                  (goto-line P))
                (message "No sibling above")))))))

;; C-c C-q — set the headline's tags (colon- or space-separated input). The
;; heading line is captured in the callback closure (read-string accepts one).
(define (org--current-tags H) (nth (org--parse-headline (org--line-text H)) 4))
(define-command (org-set-tags)
  (let ((H (org--heading-line-at-point)))
    (if H
        (read-string "Tags: " (lambda (input) (org--set-tags-apply H input))
                     (org--current-tags H))
        (message "Not on a heading"))))
(define (org--normalize-tags s)
  (string-join (filter (lambda (x) (not (equal? x "")))
                       (split-many (replace-regexp-in-string "[ \t]+" ":" (string-trim s)) ":"))
               ":"))
(define (org--set-tags-apply H input)
  (let* ((line (org--line-text H))
         (base (replace-regexp-in-string org--tag-strip-re "" line))
         (clean (string-trim input)))
    (org--replace-line H
      (if (equal? clean "")
          base
          (string-append base " :" (org--normalize-tags clean) ":")))))

;; C-c , — set or clear the headline's priority cookie.
(define-command (org-set-priority)
  (let ((H (org--heading-line-at-point)))
    (if H
        (read-string "Priority (A-C, blank clears): "
                     (lambda (input) (org--set-priority-apply H input)))
        (message "Not on a heading"))))
(define (org--set-priority-apply H input)
  (let* ((h (org--parse-headline (org--line-text H)))
         (p (string-upcase (string-trim input))))
    (org--replace-line H
      (org--render-headline (nth h 0) (nth h 1)
                            (if (>= (string-match "^[A-C]$" p) 0) p "")
                            (nth h 3) (nth h 4)))))

;; Toggle the checkbox on a `- [ ]` or `1. [ ]` list item at point; #t if it did.
(define (org-toggle-checkbox)
  (let* ((L (buffer-line)) (line (org--line-text L))
         (caps (regexp-captures "^([ \t]*(?:[-+*]|[0-9]+[.)])[ \t]+)\\[([ xX-])\\]" line)))
    (if (null? caps)
        #f
        (let* ((prefix (nth caps 1)) (state (nth caps 2))
               (new (if (equal? (string-upcase state) "X") " " "X"))
               (rest (substring line (+ (string-length prefix) 3) (string-length line))))
          (org--replace-line L (string-append prefix "[" new "]" rest))
          #t))))

;; ===========================================================================
;; ===========================================================================
;; Layer 7 — calendar / date arithmetic (pure)
;; ===========================================================================
;; The Gregorian day-count substrate (ymd->days / days->ymd / pad2) lives in
;; core.scm; this layer adds the Org-facing date parsing, formatting, and
;; relative-offset entry for scheduling, repeaters, and clocking.
(define *org-dow-names* (list "Sun" "Mon" "Tue" "Wed" "Thu" "Fri" "Sat"))
;; 1970-01-01 (day 0) is a Thursday (index 4), so (days+4) mod 7 is the weekday.
(define (org--dow-name days) (nth *org-dow-names* (modulo (+ days 4) 7)))

;; "YYYY-MM-DD" (anywhere in `s`) → (y m d), or #f.
;; (The ISO parse/format itself — parse-iso-date, iso-date->days,
;; days->iso-date — is in core.scm, shared with org-roam.)
(define org--parse-date parse-iso-date)
(define org--date-str->days iso-date->days)
;; "YYYY-MM-DD Dow", the Org timestamp body.
(define (org--days->date-str days)
  (string-append (days->iso-date days) " " (org--dow-name days)))
(define (org--today-days) (org--date-str->days (current-time "%Y-%m-%d")))

(define (org--leap? y) (and (= 0 (modulo y 4)) (or (not (= 0 (modulo y 100))) (= 0 (modulo y 400)))))
(define (org--month-days y m)
  (cond ((or (= m 1) (= m 3) (= m 5) (= m 7) (= m 8) (= m 10) (= m 12)) 31)
        ((= m 2) (if (org--leap? y) 29 28))
        (else 30)))
;; Add `n` calendar months to (y m d), clamping the day to the target month.
(define (org--add-months y m d n)
  (let* ((total (+ (* y 12) (- m 1) n))
         (ny (quotient total 12))
         (nm (+ 1 (modulo total 12))))
    (list ny nm (min d (org--month-days ny nm)))))

;; Apply a "+N", "+Nd/w/m/y" (or negative) offset to a base day count.
(define (org--apply-offset s base)
  (let* ((c (regexp-captures "^([+-])([0-9]+)([dwmy]?)$" s)))
    (if (null? c) base
        (let* ((sign (if (equal? (nth c 1) "-") -1 1))
               (num (* sign (string->number (nth c 2))))
               (unit (nth c 3)))
          (cond ((or (equal? unit "") (equal? unit "d")) (+ base num))
                ((equal? unit "w") (+ base (* 7 num)))
                ((equal? unit "m")
                 (let* ((ymd (days->ymd base))
                        (r (org--add-months (nth ymd 0) (nth ymd 1) (nth ymd 2) num)))
                   (ymd->days (nth r 0) (nth r 1) (nth r 2))))
                ((equal? unit "y")
                 (let* ((ymd (days->ymd base))
                        (r (org--add-months (nth ymd 0) (nth ymd 1) (nth ymd 2) (* 12 num))))
                   (ymd->days (nth r 0) (nth r 1) (nth r 2))))
                (else base))))))

;; Interpret a user date string against `base` (day count): "", ".", "today",
;; "tomorrow"/"yesterday", an absolute YYYY-MM-DD, or a relative ±N[dwmy].
(define (org--read-date input base)
  (let ((s (string-trim input)))
    (cond ((or (equal? s "") (equal? s ".") (equal? (string-downcase s) "today")) base)
          ((equal? (string-downcase s) "tomorrow") (+ base 1))
          ((equal? (string-downcase s) "yesterday") (- base 1))
          ((org--parse-date s) (org--date-str->days s))
          ((>= (string-match "^[+-][0-9]+[dwmy]?$" s) 0) (org--apply-offset s base))
          (else base))))

;; ===========================================================================
;; Layer 7b — properties drawers + the entry property API
;; ===========================================================================
(define (org--planning-line? line)
  (>= (string-match "^[ \t]*(SCHEDULED|DEADLINE|CLOSED):" line) 0))

;; (start . end) line indices of the :PROPERTIES: … :END: drawer belonging to
;; heading H (it may follow a planning line), or #f.
(define (org--property-drawer-bounds H)
  (let* ((lines (org--lines)) (n (length lines)))
    (let loop ((i (+ H 1)))
      (cond ((>= i n) #f)
            ((org--heading-level (nth lines i)) #f)
            ((>= (string-match "^[ \t]*:PROPERTIES:[ \t]*$" (nth lines i)) 0)
             (let end ((j (+ i 1)))
               (cond ((>= j n) #f)
                     ((>= (string-match "^[ \t]*:END:[ \t]*$" (nth lines j)) 0) (cons i j))
                     ((org--heading-level (nth lines j)) #f)
                     (else (end (+ j 1))))))
            ((org--planning-line? (nth lines i)) (loop (+ i 1)))
            (else #f)))))

;; Parse the property lines between drawer bounds [s,e] → alist (KEY . VALUE).
(define (org--drawer-props lines s e)
  (let loop ((i (+ s 1)) (acc '()))
    (if (>= i e) (reverse acc)
        (let ((c (regexp-captures "^[ \t]*:([A-Za-z0-9_@%-]+):[ \t]*(.*)$" (nth lines i))))
          (if (null? c) (loop (+ i 1) acc)
              (loop (+ i 1) (cons (cons (nth c 1) (string-trim (nth c 2))) acc)))))))

;; Case-insensitive alist lookup → the (key . value) pair, or #f.
(define (org--assoc-ci alist key)
  (let ((k (string-upcase key)))
    (let loop ((a alist))
      (cond ((null? a) #f)
            ((equal? (string-upcase (car (car a))) k) (car a))
            (else (loop (cdr a)))))))

;; The nearest ancestor heading line of H (level strictly shallower), or #f.
(define (org--parent-heading H)
  (let ((entry (org--find-heading (org--headings) H)))
    (if (not entry) #f
        (let ((lvl (nth entry 1)))
          (let loop ((hs (org--headings)) (parent #f))
            (cond ((null? hs) parent)
                  ((>= (car (car hs)) H) parent)
                  ((< (nth (car hs) 1) lvl) (loop (cdr hs) (car (car hs))))
                  (else (loop (cdr hs) parent))))))))

;; org-entry-get: the value of property KEY on heading H, or #f.
(define (org--entry-get-local H key)
  (let ((b (org--property-drawer-bounds H)))
    (if (not b) #f
        (let ((p (org--assoc-ci (org--drawer-props (org--lines) (car b) (cdr b)) key)))
          (if p (cdr p) #f)))))
(define (org-entry-get H key) (org--entry-get-local H key))

;; Like org-entry-get with inheritance: search H and its ancestors.
(define (org-entry-get-inherited H key)
  (let loop ((h H))
    (if (not h) #f
        (let ((v (org--entry-get-local h key)))
          (if v v (loop (org--parent-heading h)))))))

(define (org--render-drawer props)
  (append (list ":PROPERTIES:")
          (map (lambda (p) (string-append ":" (car p) ": " (cdr p))) props)
          (list ":END:")))

;; Line after which a new drawer is inserted: the heading, or the last
;; consecutive planning line (`SCHEDULED:` / `DEADLINE:` / `CLOSED:`) below it.
(define (org--planning-end H)
  (let* ((lines (org--lines)) (n (length lines)))
    (let loop ((i (+ H 1)) (last H))
      (if (and (< i n) (org--planning-line? (nth lines i)))
          (loop (+ i 1) i)
          last))))

(define (org--insert-lines-after idx new-lines)
  (let ((pos (+ (org--line-start idx) (utf8-length (org--line-text idx)))))
    (org--edit-keeping-point pos pos "" (string-append "\n" (join-lines new-lines)))))

;; org-entry-put: set property KEY=VALUE on heading H (creating the drawer).
(define (org-entry-put H key value)
  (let* ((lines (org--lines)) (b (org--property-drawer-bounds H)))
    (if b
        (let* ((s (car b)) (e (cdr b))
               (props (org--drawer-props lines s e))
               (existing (org--assoc-ci props key))
               (newprops (if existing
                             (map (lambda (p)
                                    (if (equal? (string-upcase (car p)) (string-upcase key))
                                        (cons (car p) value) p))
                                  props)
                             (append props (list (cons key value))))))
          (org--replace-line-range s e (org--render-drawer newprops)))
        (org--insert-lines-after (org--planning-end H)
                                 (org--render-drawer (list (cons key value)))))))

;; C-c C-x p — set a property interactively: prompt for the key, then the value
;; (prefilled with the current one). Both prompts capture their operands in the
;; callback closures.
(define-command (org-set-property)
  (let ((H (org--heading-line-at-point)))
    (if (not H) (message "Not on a heading")
        (read-string "Property: "
          (lambda (key)
            (when (not (equal? (string-trim key) ""))
              (let ((k (string-trim key)))
                (read-string (string-append k ": ")
                             (lambda (val)
                               (org-entry-put H k (string-trim val))
                               (message (string-append "Set " k)))
                             (or (org--entry-get-local H k) "")))))))))

;; org-id-get-create — return the heading's :ID:, minting and storing one if absent.
(define-command (org-id-get-create)
  (let ((H (org--heading-line-at-point)))
    (if (not H) (begin (message "Not on a heading") #f)
        (let ((existing (org--entry-get-local H "ID")))
          (if existing existing
              (let ((id (org-id-new))) (org-entry-put H "ID" id) id))))))

;; ===========================================================================
;; Layer 7c — scheduling / deadlines / timestamps (+ repeaters)
;; ===========================================================================
;; The planning line right below heading H (SCHEDULED/DEADLINE/CLOSED), or #f.
(define (org--planning-line-index H)
  (let ((lines (org--lines)))
    (if (and (< (+ H 1) (length lines)) (org--planning-line? (nth lines (+ H 1)))) (+ H 1) #f)))

;; The "<…>"/"[…]" stamp for KIND on a planning line, or #f.
(define (org--planning-get line kind)
  (let ((c (regexp-captures (string-append kind ":[ \t]*([<\\[][^]>\n]*[>\\]])") line)))
    (if (null? c) #f (nth c 1))))

(define (org--render-planning sched dead closed)
  (string-trim (string-append
              (if closed (string-append "CLOSED: " closed " ") "")
              (if dead (string-append "DEADLINE: " dead " ") "")
              (if sched (string-append "SCHEDULED: " sched " ") ""))))

(define-command (org-schedule) (org--plan-read "SCHEDULED"))
(define-command (org-deadline) (org--plan-read "DEADLINE"))
(define (org--plan-read kind)
  (let ((H (org--heading-line-at-point)))
    (if (not H) (message "Not on a heading")
        (read-string (string-append kind " (date / +Nd / today): ")
                     (lambda (input) (org--plan-apply H kind input))))))
(define (org--plan-apply H kind input)
  (let* ((stamp (string-append "<" (org--days->date-str (org--read-date input (org--today-days))) ">"))
         (pend (org--planning-end H))
         (has-plan (> pend H))
         (old (if has-plan
                  (string-join (org--slice (org--lines) (+ H 1) pend) " ")
                  ""))
         (sched (if (equal? kind "SCHEDULED") stamp (org--planning-get old "SCHEDULED")))
         (dead (if (equal? kind "DEADLINE") stamp (org--planning-get old "DEADLINE")))
         (closed (org--planning-get old "CLOSED"))
         (newline (string-append "  " (org--render-planning sched dead closed))))
    (if has-plan
        (org--replace-line-range (+ H 1) pend (list newline))
        (org--insert-lines-after H (list newline)))
    (message (string-append kind " set"))))

;; Insert an active/inactive timestamp at point.
(define-command (org-time-stamp)
  (insert (string-append "<" (org--days->date-str (org--today-days)) ">")))
(define-command (org-time-stamp-inactive)
  (insert (string-append "[" (org--days->date-str (org--today-days)) "]")))

;; --- repeaters --------------------------------------------------------------
;; Any planning line below H carries a repeater (+N / ++N / .+N with a unit)?
(define (org--has-repeater? H)
  (let ((pend (org--planning-end H)))
    (and (> pend H)
         (any? (lambda (l) (>= (string-match "(\\.\\+|\\+\\+|\\+)[0-9]+[dwmy]" l) 0))
               (org--slice (org--lines) (+ H 1) pend)))))

;; Shift one timestamp string forward per its repeater, preserving brackets and
;; the repeater cookie. `+N`/`++N` advance from the stamp's date (`++` until past
;; today); `.+N` advances from today.
(define (org--shift-stamp stamp)
  (let ((rc (regexp-captures "(\\.\\+|\\+\\+|\\+)([0-9]+)([dwmy])" stamp))
        (days (org--date-str->days stamp)))
    (if (or (null? rc) (not days)) stamp
        (let* ((mark (nth rc 1)) (num (string->number (nth rc 2))) (unit (nth rc 3))
               (offset (string-append "+" (number->string num) unit))
               (today (org--today-days))
               (newdays (cond ((equal? mark ".+") (org--apply-offset offset today))
                              ((equal? mark "++")
                               (let lp ((d (org--apply-offset offset days)))
                                 (if (> d today) d (lp (org--apply-offset offset d)))))
                              (else (org--apply-offset offset days)))))
          ;; Replace only the date and weekday: the time of day (`10:00`), the
          ;; repeater and any warning period (`-2d`) after it are kept as-is.
          (let* ((head (regexp-captures "^.[0-9]{4}-[0-9]{2}-[0-9]{2}( [^ >\\]0-9+.-]+)?" stamp))
                 (rest (if (null? head)
                           (string-append " " mark (number->string num) unit
                                          (substring stamp (- (string-length stamp) 1)
                                                     (string-length stamp)))
                           (substring stamp (string-length (car head)) (string-length stamp)))))
            (string-append (substring stamp 0 1) (org--days->date-str newdays) rest))))))

;; Shift every repeating active timestamp on a planning line.
(define (org--shift-planning line)
  (let loop ((s line) (acc ""))
    (let ((m (string-match "<[^>\n]*(\\.\\+|\\+\\+|\\+)[0-9]+[dwmy][^>\n]*>" s)))
      (if (< m 0) (string-append acc s)
          (let* ((c (regexp-captures "<[^>\n]*(\\.\\+|\\+\\+|\\+)[0-9]+[dwmy][^>\n]*>" s))
                 (whole (car c))
                 (before (byte-take s m))
                 (after (byte-drop s (+ m (utf8-length whole)))))
            (loop after (string-append acc before (org--shift-stamp whole))))))))

(define (org--repeat-task H)
  (let ((pend (org--planning-end H)))
    (when (> pend H)
      (org--replace-line-range
       (+ H 1) pend
       (map org--shift-planning (org--slice (org--lines) (+ H 1) pend))))
    (org--apply-keyword H (if (null? *org-todo-keywords*) "" (car *org-todo-keywords*)))
    (message "Repeating task shifted to next occurrence")))


;; --- list-item editing ------------------------------------------------------
;; (whole indent bullet) for a plain-list line, or #f.
(define (org--list-line-prefix line)
  (let ((c (regexp-captures "^([ \t]*)([-+*]|[0-9]+[.)])[ \t]+" line)))
    ;; A `*` bullet at column 0 is a heading, not a list item (as in Org): M-RET,
    ;; M-left/right on `* Foo` must insert / promote / demote headings.
    (if (or (null? c)
            (and (equal? (nth c 2) "*") (equal? (nth c 1) "")))
        #f
        c)))
;; M-RET on a list item — insert a sibling item below (incrementing an ordinal).
(define-command (org-insert-item)
  (let* ((L (buffer-line)) (line (org--line-text L)) (c (org--list-line-prefix line)))
    (if (not c) #f
        (let* ((indent (nth c 1)) (bullet (nth c 2))
               (n (regexp-captures "^([0-9]+)([.)])$" bullet))
               (newbullet (if (null? n) bullet
                              (string-append (number->string (+ 1 (string->number (nth n 1)))) (nth n 2))))
               ;; A checkbox item begets an unchecked one (Emacs org-insert-item).
               (cb (if (>= (string-match "^[ \t]*([-+*]|[0-9]+[.)])[ \t]+\\[[ xX-]\\]" line) 0) "[ ] " ""))
               (new (string-append indent newbullet " " cb))
               (pos (+ (org--line-start L) (utf8-length line))))
          (insert-at pos (string-append "\n" new))
          (goto-char (+ pos 1 (utf8-length new)))
          #t))))
(define (org-indent-item)
  (let* ((L (buffer-line)) (line (org--line-text L)))
    (when (org--list-line-prefix line) (org--replace-line L (string-append "  " line)))))
(define (org-outdent-item)
  (let* ((L (buffer-line)) (line (org--line-text L)))
    (when (and (org--list-line-prefix line) (>= (string-match "^  " line) 0))
      (org--replace-line L (substring line 2 (string-length line))))))
;; M-RET dispatcher: a list item on a list line, else a heading.
(define (org-meta-return)
  (if (org--list-line-prefix (org--line-text (buffer-line))) (org-insert-item) (org-insert-heading)))

;; Activation

;; (begin-line end-line lang) for the src block containing line L, or #f.
(define (org--src-block-bounds L)
  (let* ((lines (org--lines)) (n (length lines)))
    (if (>= L n)
        #f
        (let up ((i L))
          (cond ((< i 0) #f)
                ((and (< i L) (org--block-end? (nth lines i))) #f)
                ((>= (string-match "^[ \t]*#\\+[bB][eE][gG][iI][nN]_[sS][rR][cC]" (nth lines i)) 0)
                 (let dn ((j (+ i 1)))
                   (cond ((>= j n) #f)
                         ((org--block-end? (nth lines j))
                          (if (>= j L) (list i j (org--block-lang (nth lines i))) #f))
                         (else (dn (+ j 1))))))
                (else (up (- i 1))))))))

;; Chart colors. Org repaints every face on each edit (`org--fontify` clears
;; them all), so a chart's colors can't just be overlaid once. Instead each
;; written chart row's text maps to its (start end face) spans here, and the
;; fontifier paints any `: ` results line whose text it knows. Keyed by text
;; with trailing blanks trimmed, so a save that strips trailing whitespace
;; keeps the colors. Lives for the session: reopening the file shows the chart
;; uncolored until its block is run again.
(define *org--chart-rows* (hash))
(define (org--remember-chart-rows rows)
  (for-each (lambda (r)
              (set! *org--chart-rows*
                    (hash-insert *org--chart-rows* (trim-end (car r)) (cadr r))))
            rows))

;; (prefix-bytes spans) when `line` is a results line holding a known chart
;; row, else #f.
(define (org--chart-line line)
  (let ((c (regexp-captures "^([ \t]*: )" line)))
    (and (not (null? c))
         (let* ((pre (utf8-length (nth c 1)))
                (spans (hash-try-get *org--chart-rows* (trim-end (byte-drop line pre)))))
           (and spans (list pre spans))))))

(define (org--fontify-chart-line lstart lend cl)
  (let ((pre (car cl)))
    (for-each (lambda (sp)
                (let ((s (+ lstart pre (car sp))) (e (min lend (+ lstart pre (cadr sp)))))
                  (when (< s e) (org--span s e (nth sp 2)))))
              (cadr cl))))

(define (org--current-file-path)
  (let ((f (buffer-file-name)))
    (if (or (not (string? f)) (equal? f ""))
        (path-join (buffer-directory) (current-buffer))
        f)))

(define (org--output-path ext)
  ;; Prefer the visited file's real path: a uniquified buffer is named
  ;; `notes.org<dir>`, so the buffer name can't be trusted for the stem.
  (let ((f (buffer-file-name)))
    (if (and (string? f) (not (equal? f "")))
        (string-append (if (ends-with? f ".org") (substring f 0 (- (string-length f) 4)) f) ext)
        (let* ((b (current-buffer))
               (stem (if (ends-with? b ".org") (substring b 0 (- (string-length b) 4)) b)))
          (path-join (buffer-directory) (string-append stem ext))))))

;; Split a table line into trimmed cells.
(define (org--table-cells line)
  (let* ((t (string-trim line))
         (t2 (replace-regexp-in-string "\\|[ \t]*$" ""
               (replace-regexp-in-string "^[ \t]*\\|" "" t))))
    (map string-trim (split-many t2 "|"))))

