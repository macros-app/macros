;; requires: core evil modeline minor-mode

;; spell.scm — flyspell-style live spell checking with squiggly underlines.
;;
;; No dictionaries or checkers are bundled. Two backends, probed in order the
;; first time spell-mode is enabled:
;;   * 'native — the OS spell service (macOS NSSpellChecker): the system
;;     dictionaries, the user's learned words, automatic language detection.
;;     Nothing to install.
;;   * 'pipe — a persistent `aspell -a` subprocess speaking the classic
;;     ispell protocol, for platforms without an OS checker (`brew install
;;     aspell` / `apt install aspell`). hunspell and enchant speak the same
;;     protocol — point at them with (spell-set-program ...).
;;
;; `M-x spell-mode` toggles full-buffer checking (spelling + grammar on macOS).
;; `M-x spell-prog-mode` checks only syntax comments (powered by Tree-sitter)
;; so code identifiers never trigger false-positive squiggles.
;; By default, `spell-mode` auto-enables for prose files (.org, .md, .txt, …)
;; and `spell-prog-mode` auto-enables for code buffers with a Tree-sitter
;; grammar. While active, the visible region is rechecked (debounced) after
;; every edit and misspellings are painted with the "spell-error" face (wavy
;; underline). Evil / Helix normal mode:
;;   ] s  spell-next-error      [ s  spell-prev-error
;;   z =  spell-correct-word    z g  spell-learn-word-at-point
;;
;; From ~/.config/macros/init.scm:
;;   (spell-auto-enable '(".org" ".md" ".txt"))   ; customize prose auto-enable ('() to disable)
;;   (spell-auto-prog #f)                         ; disable auto spell-prog-mode in code files
;;   (spell-set-delay 600)                        ; recheck debounce (ms)
;;   (spell-set-program "hunspell" '("-a"))       ; alternative pipe checker

;; --- faces --------------------------------------------------------------------
;; Defaults so squiggles work even if the active theme predates the face; the
;; bundled themes re-declare both (load-theme wipes all face attributes).
(define (spell--register-faces)
  (set-face "spell-error" "#f14c4c")
  (set-face-wavy "spell-error" #t)
  (set-face "grammar-error" "#3794ff")
  (set-face-wavy "grammar-error" #t))
(spell--register-faces)

;; --- state ----------------------------------------------------------------------
(define *spell-backend* #f)             ; 'native | 'pipe, resolved on first enable
(define *spell-delay* 400)              ; recheck debounce (ms)
(define *spell-errors* '())             ; ((start end word) ...) absolute bytes, ascending
(define *spell-grammar-errors* '())     ; ((start end text description suggestions) ...)
(define *spell-errors-buffer* "")       ; buffer the ranges belong to
(define *spell-suggest-cache* (hash))   ; word -> suggestions, from the last pipe pass
(define *spell-auto-exts*
  '(".org" ".md" ".markdown" ".txt" ".text" ".rst" ".adoc" ".asciidoc"))
(define *spell-auto-prog* #t)           ; auto-enable spell-prog-mode in code files
(define *spell-prog-exclude-languages* '("json" "markdown"))
(define *spell-ignored* '())            ; words accepted for this session (both backends)
(define *spell-ignored-grammar* '())    ; grammar phrases ignored for this session

;; On/off is the buffer's mode stack (`spell-mode` and `spell-prog-mode` are
;; real stack entries). Reads the PRE-command snapshot — see the caveat in
;; minor-mode.scm — so code that runs in the same command as the toggle must
;; not gate on it.
(define (spell--full-on?) (minor-mode-active? 'spell-mode))
(define (spell--prog-on?) (minor-mode-active? 'spell-prog-mode))
(define (spell--on?) (or (spell--full-on?) (spell--prog-on?)))
(define (spell--active-kind)
  (cond ((spell--prog-on?) 'prog)
        ((spell--full-on?) 'full)
        (else #f)))

;; The cached error lists, valid only for the buffer they were computed in.
(define (spell--errors)
  (if (equal? *spell-errors-buffer* (current-buffer)) *spell-errors* '()))
(define (spell--grammar-errors)
  (if (equal? *spell-errors-buffer* (current-buffer)) *spell-grammar-errors* '()))
;; Store a fresh error list, dropping session-ignored words — the single
;; choke point through which every backend's results flow.
(define (spell--set-errors errors)
  (set! *spell-errors*
        (filter (lambda (e) (not (member (nth e 2) *spell-ignored*))) errors))
  (set! *spell-errors-buffer* (current-buffer)))
(define (spell--set-grammar-errors errors)
  (set! *spell-grammar-errors*
        (filter (lambda (e) (not (member (nth e 2) *spell-ignored-grammar*))) errors))
  (set! *spell-errors-buffer* (current-buffer)))

;; --- configuration ----------------------------------------------------------------
(define *spell-program* "aspell")
(define *spell-program-args* '("-a" "--encoding=utf-8"))

;; Use a different ispell-protocol checker, e.g. (spell-set-program "hunspell" '("-a")).
(define (spell-set-program program args)
  (set! *spell-program* program)
  (set! *spell-program-args* args)
  (spell--pipe-stop))

(define (spell-set-delay ms) (set! *spell-delay* ms))

;; Turn spell-mode on automatically when a file with one of these extensions
;; is opened (pass '() to disable): (spell-auto-enable '(".org" ".md" ".txt"))
(define (spell-auto-enable exts) (set! *spell-auto-exts* exts))

;; Turn spell-prog-mode (comments only) on automatically when visiting code
;; files with a Tree-sitter grammar: (spell-auto-prog #t) / (spell-auto-prog #f)
(define (spell-auto-prog on?) (set! *spell-auto-prog* (if on? #t #f)))

;; --- backend probe --------------------------------------------------------------
(define (spell--pipe-program-exists?)
  (not (equal? (executable-find *spell-program*) "")))

(define (spell--resolve-backend)
  (cond ((spell-native-available?) 'native)
        ((spell--pipe-program-exists?) 'pipe)
        (else #f)))

;; --- painting ---------------------------------------------------------------------
(define (spell--repaint)
  (clear-overlay-faces-matching "spell-error")
  (clear-overlay-faces-matching "grammar-error")
  ;; One batched overlay-set-faces call — a prose buffer can carry hundreds of
  ;; squiggles, and per-span overlay-set-face calls dominated the repaint.
  ;; Paint grammar first so a misspelling inside a grammar clause keeps its red
  ;; squiggle on top.
  (overlay-set-faces
    (append
      (map (lambda (e) (list (nth e 0) (nth e 1) "grammar-error")) (spell--grammar-errors))
      (map (lambda (e) (list (nth e 0) (nth e 1) "spell-error")) (spell--errors)))))

;; Cache and paint a backend's finished result set, whose byte offsets were
;; computed against `buffer` at edit tick `tick` — both captured when the text
;; was SENT for checking, an eval (and a subprocess round-trip) ago. If the
;; buffer has been edited or switched since, the offsets are stale: caching or
;; painting them would land squiggles shifted off their words, so skip and
;; recheck once the current burst settles. When the reply IS fresh, the
;; guard-buffer-tick covers the last gap — an edit between this eval and the
;; moment its overlay commands apply makes Rust drop the paint whole and
;; dispatch `spell--schedule` to reschedule.
(define (spell--apply-results errors grammar-errors tick buffer)
  (if (and (equal? buffer (current-buffer)) (= tick (buffer-tick)))
      (begin
        (guard-buffer-tick buffer tick "spell--schedule")
        (spell--set-errors errors)
        (spell--set-grammar-errors grammar-errors)
        (spell--repaint))
      (spell--schedule)))

;; Byte range of the lines currently on screen.
(define (spell--visible-region)
  (let ((vl (visible-lines)))
    (cons (position->byte (car vl) 0)
          (position->byte (+ (cadr vl) 1) 0))))

;; --- native backend (NSSpellChecker via spell-check-text) --------------------------
;; Requests are answered asynchronously in order, so a FIFO of
;; (region-start edit-tick buffer) entries pairs each reply with the offsets —
;; and the exact buffer text — it was computed against.
(define *spell-native-fifo* '())

(define (spell--check-native start text prog?)
  (set! *spell-native-fifo*
        (append *spell-native-fifo*
                (list (list start (buffer-tick) (current-buffer) prog?))))
  (spell-check-text text "spell--native-apply"))

;; Drop the first `n` elements of `lst` (safe if `lst` is shorter than `n`).
(define (spell--drop lst n)
  (if (or (<= n 0) (null? lst))
      lst
      (spell--drop (cdr lst) (- n 1))))

;; Callback:
;;   - Spelling row: "start\tend\tword"
;;   - Grammar row:  "start\tend\ttext\tgrammar\tdescription[\tsug1\tsug2...]"
;; Byte offsets are relative to the checked text.
(define (spell--native-apply rows)
  (unless (null? *spell-native-fifo*)
    (let* ((entry (car *spell-native-fifo*))
           (base (nth entry 0))
           (prog? (and (>= (length entry) 4) (nth entry 3))))
      (set! *spell-native-fifo* (cdr *spell-native-fifo*))
      (let loop ((lines (non-empty-lines rows)) (spell '()) (grammar '()))
        (if (null? lines)
            (spell--apply-results (reverse spell) (reverse grammar)
                                  (nth entry 1) (nth entry 2))
            (let* ((p (split-many (car lines) "\t"))
                   (s (+ base (string->number (nth p 0))))
                   (e (+ base (string->number (nth p 1))))
                   (text (nth p 2)))
              (if (and (>= (length p) 4) (equal? (nth p 3) "grammar"))
                  (if prog?
                      ;; Comment fragments routinely omit subjects/punctuation;
                      ;; keep spelling checks in `spell-prog-mode` and skip grammar.
                      (loop (cdr lines) spell grammar)
                      (let ((desc (if (>= (length p) 5) (nth p 4) ""))
                            (sugs (filter (lambda (x) (not (equal? x "")))
                                          (spell--drop p 5))))
                        (loop (cdr lines) spell
                              (cons (list s e text desc sugs) grammar))))
                  (loop (cdr lines)
                        (cons (list s e text) spell)
                        grammar))))))))

;; --- pipe backend (aspell/hunspell/enchant -a) --------------------------------------
;; One persistent process; each buffer line is sent `^`-escaped, and the
;; checker answers with zero or more `&`/`#` records then a blank terminator
;; per line. A FIFO of (line-start line-text final? edit-tick buffer) entries
;; pairs replies with the line they describe; `final?` marks a region's last
;; line, whose terminator triggers the repaint (tick + buffer let it prove the
;; offsets still describe the current text — see spell--apply-results).
(define *spell-proc* #f)
(define *spell-pipe-buf* "")
(define *spell-pipe-fifo* '())
(define *spell-pipe-acc* '())

(define (spell--pipe-ensure)
  (unless *spell-proc*
    (set! *spell-pipe-buf* "")
    (set! *spell-pipe-fifo* '())
    (set! *spell-pipe-acc* '())
    (set! *spell-proc*
          (make-process *spell-program* *spell-program-args*
                        "spell--pipe-output" "spell--pipe-exit"))
    ;; Terse mode: report only misspellings (no per-word `*` acks).
    (process-send-string *spell-proc* "!\n"))
  *spell-proc*)

(define (spell--pipe-stop)
  (when *spell-proc* (kill-process *spell-proc*))
  (set! *spell-proc* #f))

(define (spell--pipe-exit code) (set! *spell-proc* #f))

(define (spell--check-pipe start text)
  (let ((id (spell--pipe-ensure))
        (tick (buffer-tick))
        (buf (current-buffer)))
    (when (null? *spell-pipe-fifo*) (set! *spell-pipe-acc* '()))
    (let loop ((ls (split-many text "\n")) (off start) (batch '()))
      (if (null? ls)
          (set! *spell-pipe-fifo* (append *spell-pipe-fifo* (reverse batch)))
          (let ((line (car ls)))
            (process-send-string id (string-append "^" line "\n"))
            (loop (cdr ls)
                  (+ off (utf8-length line) 1)
                  (cons (list off line (null? (cdr ls)) tick buf) batch)))))))

;; Strip a single trailing CR (Windows hunspell/ispell emits CRLF).
(define (spell--strip-cr line)
  (if (ends-with? line "\r")
      (substring line 0 (- (string-length line) 1))
      line))

;; `make-process` delivers stdout one line at a time (with `\n` stripped),
;; while callers/tests may also feed raw `\n`-delimited chunks. Handle both:
;; dispatch directly when a single newline-free line arrives on an empty buffer,
;; and reassemble across chunks whenever `\n` or buffered partial data is present.
(define (spell--pipe-output chunk)
  (if (and (equal? *spell-pipe-buf* "") (not (string-contains? chunk "\n")))
      (spell--pipe-line (spell--strip-cr chunk))
      (begin
        (set! *spell-pipe-buf* (string-append *spell-pipe-buf* chunk))
        (let ((parts (split-many *spell-pipe-buf* "\n")))
          (when (and (pair? parts) (pair? (cdr parts)))
            (let loop ((ps parts))
              (if (null? (cdr ps))
                  (set! *spell-pipe-buf* (car ps))
                  (begin
                    (spell--pipe-line (spell--strip-cr (car ps)))
                    (loop (cdr ps))))))))))

(define (spell--pipe-line line)
  (cond
    ;; Version greeting, printed once at startup.
    ((starts-with? line "@") #f)
    ((or (starts-with? line "& ") (starts-with? line "# "))
     (spell--pipe-record line))
    ;; Blank terminator: the line at the head of the FIFO is fully answered.
    ((equal? line "")
     (unless (null? *spell-pipe-fifo*)
       (let ((entry (car *spell-pipe-fifo*)))
         (set! *spell-pipe-fifo* (cdr *spell-pipe-fifo*))
         (when (nth entry 2)
           (let ((acc (reverse *spell-pipe-acc*)))
             (set! *spell-pipe-acc* '())
             (spell--apply-results acc '() (nth entry 3) (nth entry 4)))))))
    (else #f)))

;; Parse one ispell record against the line context `(line-start line-text _)`:
;;   "& <word> <count> <offset>: <s1>, <s2>, ..."   (with suggestions)
;;   "# <word> <offset>"                            (none)
;; The offset is a CHARACTER position in the sent line and counts the `^`
;; escape prefix, so `offset - 1` chars precede the word in the real line
;; text; convert to bytes for the overlay (never index the buffer by chars).
(define (spell--pipe-parse record entry)
  (let* ((line-start (nth entry 0))
         (line-text (nth entry 1))
         (parts (split-many record ": "))
         (fields (split-many (car parts) " "))
         (word (nth fields 1))
         (char-off (string->number (nth fields (- (length fields) 1))))
         (prefix-chars (min (max 0 (- char-off 1)) (string-length line-text)))
         (start (+ line-start (utf8-length (substring line-text 0 prefix-chars)))))
    (list start (+ start (utf8-length word)) word
          (if (> (length parts) 1)
              (split-many (string-join (cdr parts) ": ") ", ")
              '()))))

(define (spell--pipe-record record)
  (unless (null? *spell-pipe-fifo*)
    (let* ((parsed (spell--pipe-parse record (car *spell-pipe-fifo*)))
           (word (nth parsed 2))
           (suggestions (nth parsed 3)))
      (unless (null? suggestions)
        (set! *spell-suggest-cache*
              (hash-insert *spell-suggest-cache* word suggestions)))
      (set! *spell-pipe-acc*
            (cons (list (nth parsed 0) (nth parsed 1) word) *spell-pipe-acc*)))))

;; --- checking -------------------------------------------------------------------
(define (spell--check-now)
  (let ((kind (spell--active-kind)))
    (when kind (spell--check-visible-kind kind))))

;; Unguarded: the enable path calls this directly, since its own snapshot
;; still says the mode is off. `kind` is `'full` (entire visible region) or
;; `'prog` (syntax comments only, masked to preserve exact byte offsets).
(define (spell--check-visible-kind kind)
  (let* ((region (spell--visible-region))
         (start (car region))
         (end (cdr region)))
    (when (> end start)
      (let* ((prog? (eq? kind 'prog))
             (text (if prog?
                       (spell-comment-text start end)
                       (buffer-substring start end))))
        (if (equal? text "")
            (begin
              (spell--set-errors '())
              (spell--set-grammar-errors '())
              (spell--repaint))
            (cond ((eq? *spell-backend* 'native) (spell--check-native start text prog?))
                  ((eq? *spell-backend* 'pipe) (spell--check-pipe start text))
                  (else #f)))))))

(define (spell--check-visible)
  (spell--check-visible-kind (if (spell--prog-on?) 'prog 'full)))

(define spell--debounce
  (make-debounce "spell" 400 (lambda () (when (spell--on?) (spell--check-now)))))
(define (spell--schedule)
  (when (spell--on?) (spell--debounce *spell-delay*)))

;; Cursor-line motion (paging included) can reveal unchecked text.
(define *spell-last-visible* '(-1 -1))
(define (spell--follow-view)
  (when (spell--on?)
    (let ((vl (visible-lines)))
      (unless (equal? vl *spell-last-visible*)
        (set! *spell-last-visible* vl)
        (spell--schedule)))))

;; --- mode stack entry ------------------------------------------------------------
;; `spell-mode` and `spell-prog-mode` are real stack entries: their lighters
;; render from the mode line, C-h m lists them, and they survive a major-mode
;; switch. Registered here with the raw primitive, not `define-minor-mode` —
;; see `spell--enable-kind` below.
(register-minor-mode-def "spell-mode" " spell" #f)
(register-minor-mode-def "spell-prog-mode" " spell:prog" #f)

;; The error cache is per-buffer; a switch rechecks the newly shown buffer
;; (a no-op where neither mode is on). Also auto-enable `spell-mode` on a
;; prose-mode buffer (such as `*scratch*`, which enters `org-mode` before
;; spell.scm loads) the first time it becomes active, unless the user already
;; toggled spell checking in that buffer or disabled prose auto-enable.
(define (spell--buffer-switch)
  (if (and (not (spell--on?))
           (not (null? *spell-auto-exts*))
           (spell--prose-mode?)
           (not (equal? (buffer-local-get "spell-auto-done") "t")))
      (spell--enable-kind 'full #t)
      (spell--schedule)))

;; --- the minor modes ---------------------------------------------------------------
;; The per-edit and per-motion hooks are registered on FIRST enable, not at
;; load: an unregistered hook costs nothing (registered, it dispatches to the
;; engine on every edit even when the guard then no-ops).
(define *spell-hooks-registered* #f)
(define (spell--ensure-hooks)
  (unless *spell-hooks-registered*
    (set! *spell-hooks-registered* #t)
    (add-hook "after-change-functions" "spell--schedule")
    (add-hook "post-command-hook" "spell--follow-view")))

(define (spell--clear-buffer-results)
  (spell--set-errors '())
  (spell--set-grammar-errors '())
  (clear-overlay-faces-matching "spell-error")
  (clear-overlay-faces-matching "grammar-error"))

;; Not `define-minor-mode`: its body runs BEFORE the stack push is queued and
;; cannot veto it, but spell-mode / spell-prog-mode must refuse to turn on when
;; no checker backend exists. So the toggles call enable-minor-mode /
;; disable-minor-mode themselves, only once they know the flip will happen, and
;; keep their own messages. The editor fires spell-mode-hook /
;; spell-prog-mode-hook from those primitives, as for any minor mode.
(define (spell--enable-kind kind silent?)
  (unless *spell-backend* (set! *spell-backend* (spell--resolve-backend)))
  (if (not *spell-backend*)
      (unless silent?
        (message (string-append "spell-mode: no checker — install aspell, or "
                                "(spell-set-program \"hunspell\" '(\"-a\"))")))
      (let ((mode-name (if (eq? kind 'prog) "spell-prog-mode" "spell-mode")))
        ;; `spell-mode` and `spell-prog-mode` are mutually exclusive per buffer.
        (if (eq? kind 'prog)
            (when (spell--full-on?) (disable-minor-mode "spell-mode"))
            (when (spell--prog-on?) (disable-minor-mode "spell-prog-mode")))
        (spell--ensure-hooks)
        (buffer-local-set "spell-auto-done" "t")
        (enable-minor-mode mode-name)
        (spell--check-visible-kind kind)
        (unless silent?
          (message (string-append mode-name " on ("
                                  (symbol->string *spell-backend*) ")"))))))

(define-command (spell-mode)
  (if (spell--full-on?)
      (begin
        (disable-minor-mode "spell-mode")
        (buffer-local-set "spell-auto-done" "t")
        (spell--clear-buffer-results)
        (message "spell-mode off"))
      (spell--enable-kind 'full #f)))

(define-command (spell-prog-mode)
  (if (spell--prog-on?)
      (begin
        (disable-minor-mode "spell-prog-mode")
        (buffer-local-set "spell-auto-done" "t")
        (spell--clear-buffer-results)
        (message "spell-prog-mode off"))
      (spell--enable-kind 'prog #f)))

(define *spell-prose-modes* '("org" "org-mode" "markdown" "markdown-mode"))

(define (spell--prose-mode?)
  (if (member (major-mode) *spell-prose-modes*) #t #f))

(define (spell--prose-buffer?)
  (and (not (null? *spell-auto-exts*))
       (or (ends-with-any? (string-downcase (buffer-path-or-name)) *spell-auto-exts*)
           (spell--prose-mode?))))

(define (spell--prog-buffer?)
  (let ((lang (buffer-language)))
    (and *spell-auto-prog*
         (not (equal? lang ""))
         (not (member lang *spell-prog-exclude-languages*)))))

(define (spell--maybe-auto-enable)
  (unless (or (spell--on?)
              (member (major-mode) '("hex" "grid" "term")))
    (cond ((spell--prose-buffer?) (spell--enable-kind 'full #t))
          ((spell--prog-buffer?) (spell--enable-kind 'prog #t))
          (else #f))))

;; Enable `spell-mode` on the initial buffer (e.g. `*scratch*`, which enters
;; `org-mode` before spell.scm loads) once user init.scm has had a chance to
;; customize `spell-auto-enable`.
(define (spell--after-init)
  (spell--maybe-auto-enable))

;; Also enable full `spell-mode` when switching any buffer into Org or Markdown
;; mode (e.g. a new unsaved scratch buffer), unless the user disabled prose
;; auto-enable with `(spell-auto-enable '())`.
(define (spell--maybe-auto-enable-prose)
  (when (and (not (null? *spell-auto-exts*))
             (not (spell--full-on?)))
    (spell--enable-kind 'full #t)))

;; --- navigation -----------------------------------------------------------------
(define (spell--error-after pos)
  (let loop ((es (spell--errors)))
    (cond ((null? es) #f)
          ((> (car (car es)) pos) (car es))
          (else (loop (cdr es))))))

(define (spell--error-before pos)
  (let loop ((es (spell--errors)) (best #f))
    (cond ((null? es) best)
          ((< (car (car es)) pos) (loop (cdr es) (car es)))
          (else best))))

;; Native fallback for ]s past the cached (visible) errors: scan the rest of
;; the buffer on demand — the whole-buffer "keep hitting next" flow. Skips
;; session-ignored words (the OS scan doesn't know about them).
(define *spell-next-base* 0)
(define *spell-next-prog* #f)
(define (spell--native-next-apply rows)
  (let loop ((lines (non-empty-lines rows)))
    (if (null? lines)
        (message "No more spelling errors")
        (let* ((p (split-many (car lines) "\t"))
               (is-grammar (and (>= (length p) 4) (equal? (nth p 3) "grammar")))
               (skip (or (and is-grammar *spell-next-prog*)
                         (if is-grammar
                             (member (nth p 2) *spell-ignored-grammar*)
                             (member (nth p 2) *spell-ignored*)))))
          (if skip
              (loop (cdr lines))
              (goto-char (+ *spell-next-base* (string->number (nth p 0)))))))))

(define-command (spell-next-error)
  (let ((e (spell--error-after (point))))
    (cond (e (goto-char (nth e 0)))
          ((eq? *spell-backend* 'native)
           (let* ((from (min (point-max) (+ (point) 1)))
                  (prog? (spell--prog-on?))
                  (text (if prog?
                            (spell-comment-text from (point-max))
                            (buffer-substring from (point-max)))))
             (if (equal? text "")
                 (message "No more spelling errors")
                 (begin
                   (set! *spell-next-base* from)
                   (set! *spell-next-prog* prog?)
                   (spell-check-text text "spell--native-next-apply")))))
          (else (message "No more spelling errors")))))

(define-command (spell-prev-error)
  (let ((e (spell--error-before (point))))
    (if e
        (goto-char (nth e 0))
        (message "No previous spelling error"))))

;; --- corrections ----------------------------------------------------------------
(define (spell--error-at pos)
  (let loop ((es (spell--errors)))
    (cond ((null? es) #f)
          ((and (<= (car (car es)) pos) (< pos (nth (car es) 1))) (car es))
          (else (loop (cdr es))))))

(define (spell--grammar-error-at pos)
  (let loop ((es (spell--grammar-errors)))
    (cond ((null? es) #f)
          ((and (<= (car (car es)) pos) (< pos (nth (car es) 1))) (car es))
          (else (loop (cdr es))))))

;; The word to operate on: the cached error under point, else the plain word
;; at point (so z= / zg work even before a check pass has run).
(define (spell--word-range)
  (let ((e (spell--error-at (point))))
    (if e (cons (nth e 0) (nth e 1)) (evil-word-at-point))))

;; Add `word` to the permanent dictionary (backend-appropriate).
(define (spell--learn word)
  (if (eq? *spell-backend* 'native)
      (spell-learn-word word)
      ;; ispell protocol: `*word` adds to the personal dictionary,
      ;; `#` saves it to disk.
      (process-send-string (spell--pipe-ensure)
                           (string-append "*" word "\n#\n")))
  (message (string-append "Added to dictionary: " word))
  (spell--schedule))

;; Accept `word` for this session only: a Scheme-side ignore list filtered in
;; spell--set-errors, so it works identically on both backends.
(define (spell--ignore word)
  (unless (member word *spell-ignored*)
    (set! *spell-ignored* (cons word *spell-ignored*)))
  (spell--set-errors (spell--errors))
  (spell--repaint)
  (message (string-append "Ignoring: " word)))

;; Accept a grammar phrase for this session only.
(define (spell--ignore-grammar text)
  (unless (member text *spell-ignored-grammar*)
    (set! *spell-ignored-grammar* (cons text *spell-ignored-grammar*)))
  (spell--set-grammar-errors (spell--grammar-errors))
  (spell--repaint)
  (message "Ignored grammar suggestion"))

;; Corrections as a Helm session: RET replaces the word with the selected
;; suggestion; M-a offers "add to dictionary" / "ignore" for the ORIGINAL
;; word (so a suggestion doesn't have to be picked to accept the spelling).
(define (spell--offer-corrections word start end suggestions)
  (if (null? suggestions)
      (message (string-append "No suggestions for " word))
      (helm (list (list (string-append "Corrections: " word)
                        suggestions
                        (list (list "Replace"
                                    (callback->name
                                     (lambda (choice)
                                       (replace-region start end choice)
                                       (spell--schedule))))
                              (list (string-append "Add \"" word "\" to dictionary")
                                    (callback->name (lambda (_) (spell--learn word))))
                              (list (string-append "Ignore \"" word "\" this session")
                                    (callback->name (lambda (_) (spell--ignore word))))))))))

(define (spell--offer-grammar-corrections text start end desc suggestions)
  (let ((heading (if (equal? desc "")
                     (string-append "Grammar: " text)
                     (string-append "Grammar: " desc))))
    (if (null? suggestions)
        (message heading)
        (helm (list (list heading
                          suggestions
                          (list (list "Replace"
                                      (callback->name
                                       (lambda (choice)
                                         (replace-region start end choice)
                                         (spell--schedule))))
                                (list "Ignore this session"
                                      (callback->name
                                       (lambda (_) (spell--ignore-grammar text)))))))))))

;; Stash for the native suggestion round-trip (one interactive query at a time).
(define *spell-offer* #f)
(define (spell--suggest-apply rows)
  (when *spell-offer*
    (let ((offer *spell-offer*))
      (set! *spell-offer* #f)
      (offer (non-empty-lines rows)))))

;; Find a cached grammar error matching `pos`, or falling back to matching `text`
;; (covers edits that shifted the Rust overlay before the debounced recheck ran).
(define (spell--grammar-error-near pos text)
  (or (spell--grammar-error-at pos)
      (let loop ((es (spell--grammar-errors)))
        (cond ((null? es) #f)
              ((equal? (nth (car es) 2) text) (car es))
              (else (loop (cdr es)))))))

;; Context-menu query invoked by Rust on right-click over a spell or grammar
;; squiggle. Receives Rust's live (edit-adjusted) span `(start end text)` so
;; right-clicking right after an edit still resolves before the recheck timer
;; fires. Delivers results via `context-menu-set-prose`.
(define *spell-ctx-offer* #f)
(define (spell--ctx-suggest-apply rows)
  (when *spell-ctx-offer*
    (let ((offer *spell-ctx-offer*))
      (set! *spell-ctx-offer* #f)
      (offer (non-empty-lines rows)))))

(define (spell--context-menu-query seq is-grammar start end text)
  (if is-grammar
      (let ((ge (spell--grammar-error-near start text)))
        (if ge
            (context-menu-set-prose seq "grammar" start end text
                                    (nth ge 3) (nth ge 4))
            (context-menu-set-prose seq "grammar" start end text "" '())))
      (if (eq? *spell-backend* 'native)
          (begin
            (set! *spell-ctx-offer*
                  (lambda (sugs)
                    (context-menu-set-prose seq "spell" start end text "" sugs)))
            (spell-suggest text "spell--ctx-suggest-apply"))
          (let ((cached (hash-try-get *spell-suggest-cache* text)))
            (context-menu-set-prose seq "spell" start end text ""
                                    (if cached cached '()))))))

(define-command (spell-correct-word)
  (let ((se (spell--error-at (point)))
        (ge (spell--grammar-error-at (point))))
    (cond
      (se
       (let ((start (nth se 0))
             (end (nth se 1))
             (word (nth se 2)))
         (if (eq? *spell-backend* 'native)
             (begin
               (set! *spell-offer*
                     (lambda (suggestions)
                       (spell--offer-corrections word start end suggestions)))
               (spell-suggest word "spell--suggest-apply"))
             (let ((cached (hash-try-get *spell-suggest-cache* word)))
               (spell--offer-corrections word start end
                                         (if cached cached '()))))))
      (ge
       (spell--offer-grammar-corrections
        (nth ge 2) (nth ge 0) (nth ge 1) (nth ge 3) (nth ge 4)))
      (else
       (let ((r (evil-word-at-point)))
         (if (not r)
             (message "No word at point")
             (let* ((start (car r))
                    (end (cdr r))
                    (word (buffer-substring start end)))
               (if (eq? *spell-backend* 'native)
                   (begin
                     (set! *spell-offer*
                           (lambda (suggestions)
                             (spell--offer-corrections word start end suggestions)))
                     (spell-suggest word "spell--suggest-apply"))
                   (let ((cached (hash-try-get *spell-suggest-cache* word)))
                     (spell--offer-corrections word start end
                                               (if cached cached '())))))))))))

;; Run `action` on the word at point, or complain if there isn't one.
(define (spell--with-word-at-point action)
  (let ((r (spell--word-range)))
    (if (not r)
        (message "No word at point")
        (action (buffer-substring (car r) (cdr r))))))

(define-command (spell-learn-word-at-point)
  (spell--with-word-at-point spell--learn))

(define-command (spell-ignore-word-at-point)
  (spell--with-word-at-point spell--ignore))

;; --- triggers / keys -------------------------------------------------------------
;; (after-change-functions and post-command-hook register on first enable —
;; see spell--ensure-hooks. These two are infrequent and stay cheap.)
(add-hook "after-init-hook" "spell--after-init")
(add-hook "buffer-switch-hook" "spell--buffer-switch")
(add-hook "find-file-hook" "spell--maybe-auto-enable")
(add-hook "org-mode-hook" "spell--maybe-auto-enable-prose")
(add-hook "markdown-mode-hook" "spell--maybe-auto-enable-prose")
(add-hook "prose-mode-hook" "spell--maybe-auto-enable-prose")

;; Modal keys go on BOTH Normal maps: `evil-normal` alone left Helix users with
;; no spell keys at all (the two styles have separate keymaps — see
;; `evil_keymap`). `]s` / `[s` / `z=` / `zg` are the same in vim and Helix.
(for-each
 (lambda (km)
   (define-key km "] s" 'spell-next-error)
   (define-key km "[ s" 'spell-prev-error)
   (define-key km "z =" 'spell-correct-word)
   (define-key km "z g" 'spell-learn-word-at-point))
 (list "evil-normal" "helix-normal"))
