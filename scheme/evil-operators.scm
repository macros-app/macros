;; requires: core evil-motions
;; Evil operator grammar, operator-pending keymap, tree-sitter motions, comments, and numbers.

;; --- text objects (iw/aw, quotes, pairs, ip/ap) ----------------------------------
;; `d i w`, `c a (`, `y i "` , visual `i w`, … — each object computes a byte
;; range from the snapshot; the operator issues the edit. ASCII word class and
;; plain char scans (escapes/strings are not understood) — the vim 90% case.

;; i"/a" (and '/`) — the quote pair on the current line containing point, else
;; the next pair to the right; quotes pair up left to right (escapes ignored).
(define (evil-object-quote qch inner)
  (let* ((b (line-bounds))
         (ls (max (point-min) (car b))) (le (min (point-max) (cadr b))) (p (point))
         (positions (let loop ((i ls) (acc '()))
                      (cond ((>= i le) (reverse acc))
                            ((equal? (buffer-substring i (+ i 1)) qch) (loop (+ i 1) (cons i acc)))
                            (else (loop (+ i 1) acc))))))
    (let loop ((ps positions))
      (cond ((or (null? ps) (null? (cdr ps))) #f)
            ((or (and (<= (car ps) p) (<= p (cadr ps)))  ; contains point,
                 (> (car ps) p))                          ; or first pair past it
             (if inner (cons (+ (car ps) 1) (cadr ps)) (cons (car ps) (+ (cadr ps) 1))))
            (else (loop (cddr ps)))))))

;; i(/a( and friends — the innermost open/close pair containing point,
;; nesting-aware, scanning the whole buffer once (byte offsets tracked through
;; multibyte chars via char-bytes).
(define (evil-object-pair open close inner)
  (let ((p (point)) (mn (point-min)))
    (let loop ((chars (string->list (buffer-substring mn (point-max))))
               (i mn) (stack '()) (best #f))
      (if (null? chars)
          (and best
               (if inner (cons (+ (car best) 1) (cdr best))
                   (cons (car best) (+ (cdr best) 1))))
          (let* ((ch (car chars)) (w (char-bytes ch)) (cs (list->string (list ch))))
            (cond ((equal? cs open) (loop (cdr chars) (+ i w) (cons i stack) best))
                  ((equal? cs close)
                   (if (null? stack)
                       (loop (cdr chars) (+ i w) stack best)
                       (let* ((o (car stack))
                              (hit (and (<= o p) (<= p i)
                                        (or (not best) (> o (car best))))))
                         (loop (cdr chars) (+ i w) (cdr stack)
                               (if hit (cons o i) best)))))
                  (else (loop (cdr chars) (+ i w) stack best))))))))

;; ip/ap — the paragraph as lines (linewise, incl. trailing newline); `a` also
;; takes the blank lines after it.
(define (evil-object-paragraph inner)
  (let ((b (paragraph-bounds (point))) (mx (point-max)))
    (and b
         (let* ((s (car b)) (e (min mx (+ (cadr b) 1))))
           (if inner
               (cons s e)
               (cons s (let loop ((i e))
                         (cond ((>= i mx) mx)
                               ((blank-line-at? i) (loop (min mx (+ (line-end-pos i) 1))))
                               (else i)))))))))

;; A text object as (type start end), type "line" or "char". The tree-sitter
;; objects decide their own type; of the rest only paragraphs are linewise.
(define (evil-object-range-typed kind obj)
  (let ((inner (equal? kind "i")))
    (cond ((equal? obj "function") (evil-ts-typed (evil-ts-object "function" inner)))
          ((equal? obj "class")    (evil-ts-typed (evil-ts-object "class" inner)))
          ((equal? obj "argument") (evil-ts-typed (evil-ts-argument inner)))
          ((equal? obj "comment")  (evil-ts-typed (evil-ts-comment inner)))
          (else
           (let ((r (evil-object-range kind obj)))
             (and r (list (if (equal? obj "para") "line" "char") (car r) (cdr r))))))))
(define (evil-ts-typed r) (and r (list (car r) (cadr r) (cddr r))))
(define (evil-object-range kind obj)
  (let ((inner (equal? kind "i")))
    (cond ((member obj '("function" "class" "argument" "comment"))
           (let ((r (evil-object-range-typed kind obj))) (and r (cons (cadr r) (caddr r)))))
          ((equal? obj "word")    (evil-object-word inner))
          ((equal? obj "para")    (evil-object-paragraph inner))
          ((equal? obj "dquote")  (evil-object-quote "\"" inner))
          ((equal? obj "squote")  (evil-object-quote "'" inner))
          ((equal? obj "btick")   (evil-object-quote "`" inner))
          ((equal? obj "paren")   (evil-object-pair "(" ")" inner))
          ((equal? obj "brace")   (evil-object-pair "{" "}" inner))
          ((equal? obj "bracket") (evil-object-pair "[" "]" inner))
          ((equal? obj "angle")   (evil-object-pair "<" ">" inner))
          (else #f))))

;; The operator half: op is "change" / "delete" / "yank" / "select" (visual).
;; Deletes go through kill-region-between (register + clipboard, like d/x);
;; yanks select-then-save so the kill ring and OS clipboard both get it.
(define (evil-object-cmd op kind obj)
  (if (and (buffer-read-only?) (or (equal? op "delete") (equal? op "change")))
      (message "Buffer is read-only")
      (let* ((typed (evil-object-range-typed kind obj))
             (r (and typed (cons (cadr typed) (caddr typed)))))
        (when (and r (< (car r) (cdr r)))
          (let ((s (car r)) (e (cdr r)))
            (if (equal? (car typed) "line") (evil-set-linewise) (evil-set-charwise))
            (cond ((equal? op "delete") (kill-region-between s e))
                  ((equal? op "change") (kill-region-between s e) (evil-insert-state))
                  ((equal? op "yank")   (set-region s e) (kill-ring-save) (goto-char s))
                  ;; Visual is inclusive of the char under the cursor, so park the
                  ;; cursor ON the object's last char, not just past it.
                  ((equal? op "select") (set-region s (grapheme-backward e)))))))))

;; Object keys → object names; every (c/d/y) × (i/a) × key chord is generated
;; below, plus visual-mode `i <key>` / `a <key>` selection. b/B are the vim
;; aliases for (/{.
(define *evil-text-objects*
  (list (cons "w" "word") (cons "p" "para")
        (cons "\"" "dquote") (cons "'" "squote") (cons "`" "btick")
        (cons "(" "paren") (cons ")" "paren") (cons "b" "paren")
        (cons "{" "brace") (cons "}" "brace") (cons "shift-b" "brace")
        (cons "[" "bracket") (cons "]" "bracket")
        (cons "<" "angle") (cons ">" "angle")
        ;; tree-sitter objects (af if ac ic aa ia a/ i/)
        (cons "f" "function") (cons "c" "class") (cons "a" "argument") (cons "/" "comment")))
(for-each
 (lambda (to)
   (for-each
    (lambda (kind)
      (define-key "evil-visual"
        (string-append kind " " (car to))
        (string-append "evil-object-cmd \"select\" \"" kind "\" \"" (cdr to) "\"")))
    (list "i" "a")))
 *evil-text-objects*)


;; --- the operator grammar (d/c/y/>/</=/gu/gU/g~/gq/gw/g?/gc × any motion) -----
;; Vim's `{count}{operator}{count}{motion}`: an operator key is bound to
;; `(evil-operator "name")`, which the editor turns into OPERATOR-PENDING state;
;; the next keys resolve against the "evil-operator" keymap (motions + text
;; objects, below), with digits as the motion count and `v`/`V` forcing the
;; motion charwise/linewise. The doubled operator (`dd`, `>>`, `gUU`) is "the
;; current line(s)". The editor then dispatches ONE self-contained call:
;;
;;   (evil-operate "delete" 6 "" (lambda () (evil-motion "w")))   ; 2d3w
;;
;; so a macro or `.` replays it with no pending state. `evil-operate` runs the
;; motion thunk (which returns `(type from to)` computed from the snapshot),
;; turns it into a byte range per Vim's exclusive/inclusive/linewise rules, and
;; applies the operator. Add your own operator with `evil-define-operator` and
;; bind a key to `evil-operator "name"`; add a motion with `evil-define-motion`.

(define *evil-motion-count* 0)        ; count for the running motion (0 = none)
(define *evil-op-name* "")            ; the operator the motion runs under
(define (evil-mcount) (max 1 *evil-motion-count*))

;; Motion results: (list type from to). `type` is "exclusive", "inclusive",
;; "line", "exclusive!" (exclusive, but skip Vim's end-of-line adjustment), or
;; "obj-char" / "obj-line" (a text object: an absolute range).
(define (evil-mres type to) (list type (point) to))

;; Apply `f` (pos → pos) `n` times, stopping early once it stops moving.
(define (evil-repeat-pos f p n)
  (let loop ((p p) (k n))
    (if (<= k 0)
        p
        (let ((q (f p)))
          (if (= q p) p (loop q (- k 1)))))))

;; First non-blank byte of the line holding `pos`.
(define (evil-first-nonblank-pos pos)
  (evil-skip-blanks-to (line-start-pos pos) (line-end-pos pos)))

;; Byte offset at char column `col` (clamped) on line `ln`.
(define (evil-line-col-pos ln col) (pos-at-char-column ln col))

;; First accessible line (0 unless narrowed).
(define (evil-first-line) (line-of-pos (point-min)))

;; Target of a vertical motion to line `ln`, keeping point's column.
(define (evil-vertical-target ln)
  (max (point-min)
       (min (point-max)
            (evil-line-col-pos (max (evil-first-line) (min ln (evil-last-line)))
                               (char-column (point))))))

;; `w`/`W` under an operator: the n-th next word start, except that when the
;; last word moved over ends its line the range stops at that line's end (Vim:
;; `dw` on a line's last word never joins the next line).
(define (evil-word-op-target p n step)
  (let* ((q (evil-repeat-pos step p (- n 1)))
         (nx (step q))
         (le (line-end-pos q)))
    (if (and (> nx le) (< q le)) le nx)))

;; `cw` / `cW`: Vim's special case — like `ce`, but from inside a word only
;; to that word's end (the char run under point).
(define (evil-change-word-target p n bigword)
  (let* ((run-end (if bigword
                      (let ((le (line-end-pos p)))
                        (let loop ((i p))
                          (if (and (< i le) (not (evil-blank-pos? i))) (loop (+ i 1)) i)))
                      (cdr (or (evil-object-word #t) (cons p (grapheme-forward p))))))
         (end-step (if bigword bigword-forward-end word-forward-end)))
    (let loop ((r run-end) (k (- n 1)))
      (if (<= k 0)
          r
          (loop (grapheme-forward (end-step (grapheme-backward r))) (- k 1))))))

;; --- sentences ( ) -------------------------------------------------------------
;; A sentence ends at . ! or ? (plus any closing )]"' chars) followed by
;; whitespace; a blank line also starts one. The next sentence starts at the
;; first non-blank after that.
(define *evil-sentence-re* "[.!?][)\\]\"']*[ \t\n]+[^ \t\n]|\n[ \t]*\n[ \t\n]*[^ \t\n]")
(define (evil-sentence-starts from to)
  (let loop ((m (buffer-regex-matches *evil-sentence-re* from to)) (acc '()))
    (if (or (null? m) (null? (cdr m)))
        (reverse acc)
        (loop (cddr m) (cons (grapheme-backward (cadr m)) acc)))))
(define (evil-sentence-forward-pos p)
  (let* ((mx (point-max))
         (starts (evil-sentence-starts p (min mx (+ p 20000)))))
    (let loop ((ss starts))
      (cond ((null? ss) mx)
            ((> (car ss) p) (car ss))
            (else (loop (cdr ss)))))))
(define (evil-sentence-backward-pos p)
  (let* ((from (max 0 (- p 20000)))
         (starts (cons from (evil-sentence-starts from p))))
    (let loop ((ss starts) (best 0))
      (cond ((null? ss) best)
            ((< (car ss) p) (loop (cdr ss) (car ss)))
            (else best)))))
(define (evil-forward-sentence)
  (goto-char (evil-repeat-pos evil-sentence-forward-pos (point) (evil-count))))
(define (evil-backward-sentence)
  (goto-char (evil-repeat-pos evil-sentence-backward-pos (point) (evil-count))))
(define (evil-forward-sentence-visual)
  (select-to (evil-repeat-pos evil-sentence-forward-pos (point) (evil-count))))
(define (evil-backward-sentence-visual)
  (select-to (evil-repeat-pos evil-sentence-backward-pos (point) (evil-count))))

;; H / M / L — screen lines (top / middle / bottom of the window).
;; `(visible-lines)` is (first end) with `end` EXCLUSIVE and overscanned: Rust
;; computes end = first + ceil(viewport/line-height) + 1, clamped to the line
;; count. So unclamped, the last FULLY visible line is end - 3 (the partial
;; bottom row and the overscan row excluded; off by one only when the viewport
;; is an exact multiple of the line height). When clamped at the buffer end the
;; buffer's last line is (at most a row or two past) the bottom — use it.
(define (evil-visible-bottom vl)
  (let ((top (car vl)) (end (cadr vl)))
    (if (>= end (line-count))
        (evil-last-line)
        (min (evil-last-line) (max top (- end 3))))))
(define (evil-screen-line which n)
  (let* ((vl (visible-lines)) (top (car vl)) (bot (evil-visible-bottom vl)))
    (cond ((equal? which "H") (min bot (+ top (- n 1))))
          ((equal? which "L") (max top (- bot (- n 1))))
          (else (quotient (+ top bot) 2)))))

;; User-defined motions: name → thunk returning a motion result.
(define *evil-user-motions* (hash))
(define (evil-define-motion name thunk)
  (set! *evil-user-motions* (hash-insert *evil-user-motions* name thunk)))

;; The motion table. Every motion computes from the snapshot (point, buffer)
;; and the motion count; #f means "fails" (Vim beeps; the operator is dropped).
;; Built-ins live in their own hash, name → (lambda (p n raw) …) with p = point,
;; n = the motion count (at least 1) and raw = the typed count (0 when none).
;; They are consulted BEFORE `evil-define-motion` entries, so a user motion can
;; add a name but not shadow a built-in one.
(define *evil-builtin-motions* (hash))
(define (evil-builtin-motion name proc)
  (set! *evil-builtin-motions* (hash-insert *evil-builtin-motions* name proc)))
(define (evil-motion name)
  (let ((builtin (hash-try-get *evil-builtin-motions* name)))
    (if builtin
        (builtin (point) (evil-mcount) *evil-motion-count*)
        (let ((user (hash-try-get *evil-user-motions* name)))
          (and user (user))))))

;; The n-th line below point (clamped to the last line), at column 0.
(define (evil-motion-nth-line-start p n)
  (pos-at-char-column (min (evil-last-line) (+ (line-of-pos p) (- n 1))) 0))

;; Motions that just step a position function `n` times: (name type step).
(for-each
 (lambda (row)
   (let ((type (cadr row)) (step (caddr row)))
     (evil-builtin-motion (car row)
                          (lambda (p n raw) (evil-mres type (evil-repeat-pos step p n))))))
 (list (list "b"  "exclusive" word-backward-start)
       (list "B"  "exclusive" bigword-backward-start)
       (list "e"  "inclusive" word-forward-end)
       (list "E"  "inclusive" bigword-forward-end)
       (list "ge" "inclusive" word-backward-end)
       (list "gE" "inclusive" bigword-backward-end)
       (list "}"  "exclusive" paragraph-forward-pos)
       (list "{"  "exclusive" paragraph-backward-pos)
       (list ")"  "exclusive" evil-sentence-forward-pos)
       (list "("  "exclusive" evil-sentence-backward-pos)))

(evil-builtin-motion "line"                    ; dd / cc / yy / >> …
  (lambda (p n raw) (list "line" p (evil-motion-nth-line-start p n))))
(evil-builtin-motion "_"
  (lambda (p n raw) (list "line" p (evil-motion-nth-line-start p n))))
(evil-builtin-motion "h"
  (lambda (p n raw)
    (let ((ls (line-start-pos p)))
      (and (> p ls)
           (evil-mres "exclusive"
                      (evil-repeat-pos (lambda (q) (if (> q ls) (grapheme-backward q) q)) p n))))))
(evil-builtin-motion "l"
  (lambda (p n raw)
    (let ((le (line-end-pos p)))
      (and (< p le)
           (evil-mres "exclusive"
                      (evil-repeat-pos (lambda (q) (if (< q le) (grapheme-forward q) q)) p n))))))
(evil-builtin-motion "j"
  (lambda (p n raw)
    (let ((ln (line-of-pos p)))
      (and (< ln (evil-last-line)) (list "line" p (evil-vertical-target (+ ln n)))))))
(evil-builtin-motion "k"
  (lambda (p n raw)
    (let ((ln (line-of-pos p)))
      (and (> ln (evil-first-line)) (list "line" p (evil-vertical-target (- ln n)))))))
(evil-builtin-motion "+"
  (lambda (p n raw)
    (let ((ln (line-of-pos p)))
      (and (< ln (evil-last-line))
           (list "line" p (evil-first-nonblank-pos (evil-vertical-target (+ ln n))))))))
(evil-builtin-motion "-"
  (lambda (p n raw)
    (let ((ln (line-of-pos p)))
      (and (> ln (evil-first-line))
           (list "line" p (evil-first-nonblank-pos (evil-vertical-target (- ln n))))))))
;; w / W: under `c` on a non-blank, Vim's cw acts like ce.
(define (evil-word-motion p n bigword)
  (if (and (equal? *evil-op-name* "change") (not (evil-blank-pos? p)) (< p (line-end-pos p)))
      (evil-mres "exclusive!" (evil-change-word-target p n bigword))
      (evil-mres "exclusive" (evil-word-op-target p n (if bigword bigword-forward-start word-forward-start)))))
(evil-builtin-motion "w" (lambda (p n raw) (evil-word-motion p n #f)))
(evil-builtin-motion "W" (lambda (p n raw) (evil-word-motion p n #t)))
(evil-builtin-motion "0" (lambda (p n raw) (evil-mres "exclusive" (line-start-pos p))))
(evil-builtin-motion "^" (lambda (p n raw) (evil-mres "exclusive" (evil-first-nonblank-pos p))))
(evil-builtin-motion "$"
  (lambda (p n raw) (evil-mres "exclusive!" (line-end-pos (evil-motion-nth-line-start p n)))))
(evil-builtin-motion "g_"
  (lambda (p n raw)
    (let* ((ls (evil-motion-nth-line-start p n))
           (le (line-end-pos ls))
           (last (let loop ((i le))
                   (if (and (> i ls) (evil-blank-pos? (- i 1))) (loop (- i 1)) i))))
      (evil-mres "exclusive!" last))))
(evil-builtin-motion "|"
  (lambda (p n raw) (evil-mres "exclusive" (evil-line-col-pos (line-of-pos p) (- n 1)))))
(evil-builtin-motion "gg"
  (lambda (p n raw)
    (let* ((first (evil-first-line))
           (ln (if (> raw 0) (max first (min (evil-last-line) (- raw 1))) first)))
      (list "line" p (evil-first-nonblank-pos
                      (max (point-min) (pos-at-char-column ln 0)))))))
(evil-builtin-motion "G"
  (lambda (p n raw)
    (let* ((first (evil-first-line))
           (last (evil-last-line))
           (ln (if (> raw 0) (max first (min last (- raw 1))) last)))
      (list "line" p (evil-first-nonblank-pos
                      (max (point-min) (pos-at-char-column ln 0)))))))
(evil-builtin-motion "%"
  (lambda (p n raw)
    (if (> raw 0)
        ;; N% → line ceil(N × lines / 100), 1-based, over the accessible lines
        ;; (excluding the phantom one after a trailing newline).
        (let* ((first (evil-first-line))
               (nlines (+ (- (evil-last-line) first) 1))
               (ln (min nlines (quotient (+ (* raw nlines) 99) 100))))
          (list "line" p (max (point-min) (pos-at-char-column (+ first (max 0 (- ln 1))) 0))))
        (let ((tg (evil-matchit-target))) (and tg (evil-mres "inclusive" tg))))))
(for-each
 (lambda (which)
   (evil-builtin-motion which
     (lambda (p n raw)
       (list "line" p (evil-first-nonblank-pos (pos-at-char-column (evil-screen-line which n) 0))))))
 (list "H" "M" "L"))
(evil-builtin-motion ";" (lambda (p n raw) (evil-find-motion *evil-find-forward* n #t)))
(evil-builtin-motion "," (lambda (p n raw) (evil-find-motion (not *evil-find-forward*) n #t)))
(evil-builtin-motion "n" (lambda (p n raw) (evil-search-motion (search-query) (search-forward?) n)))
(evil-builtin-motion "N" (lambda (p n raw) (evil-search-motion (search-query) (not (search-forward?)) n)))
(evil-builtin-motion "*" (lambda (p n raw) (evil-search-word-motion #t n)))
(evil-builtin-motion "#" (lambda (p n raw) (evil-search-word-motion #f n)))

;; f/F/t/T as operator motions: `(evil-motion-find "f" "x")` (the editor fills
;; in the char). f/t are inclusive, F/T exclusive — as in Vim.
(define (evil-motion-find kind ch)
  (set! *evil-find-char* ch)
  (set! *evil-find-till* (or (equal? kind "t") (equal? kind "T")))
  (set! *evil-find-forward* (or (equal? kind "f") (equal? kind "t")))
  (evil-find-motion *evil-find-forward* (evil-mcount) #f))
;; `repeat` (; and ,): a till re-search starts one grapheme on, as in
;; `evil-find-repeat-dir`, or it re-finds the char point is parked before.
(define (evil-find-motion forward n repeat)
  (and *evil-find-char*
       (let* ((p (point))
              (from (if (and repeat *evil-find-till*)
                        (if forward (grapheme-forward p) (grapheme-backward p))
                        p))
              (tg (evil-find-nth from *evil-find-char* *evil-find-till* forward n)))
         (and tg (evil-mres (if forward "inclusive" "exclusive") tg)))))

;; Mark motions under an operator: `d'a` (linewise) / `` d`a `` (exclusive).
(define (evil-motion-mark m exact)
  (let ((pos (mark-position (if (equal? m "`") "'" m))))
    (and (>= pos 0)
         (if exact (evil-mres "exclusive" pos) (list "line" (point) pos)))))

;; H / M / L in Normal / Visual: the top / middle / bottom screen line (with a
;; count, that many lines in from the top / bottom), on its first non-blank.
(define (evil-screen-goto which extend)
  (let ((pos (evil-first-nonblank-pos (pos-at-char-column (evil-screen-line which (evil-count)) 0))))
    (if extend (select-to pos) (goto-char pos))))
(define (evil-window-top)           (evil-screen-goto "H" #f))
(define (evil-window-middle)        (evil-screen-goto "M" #f))
(define (evil-window-bottom)        (evil-screen-goto "L" #f))
(define (evil-window-top-visual)    (evil-screen-goto "H" #t))
(define (evil-window-middle-visual) (evil-screen-goto "M" #t))
(define (evil-window-bottom-visual) (evil-screen-goto "L" #t))

;; Search motions (`d/foo`, `dn`): exclusive, to the n-th match.
(define (evil-search-motion pattern forward n)
  (and (not (equal? pattern ""))
       (let loop ((from (point)) (k n))
         (let ((hit (regex-search-pos pattern from forward)))
           (cond ((< hit 0) #f)
                 ((<= k 1) (evil-mres "exclusive" hit))
                 (else (loop hit (- k 1))))))))
(define (evil-motion-search pattern forward)
  (set-search-query pattern forward)
  (evil-search-motion pattern forward (evil-mcount)))
(define (evil-search-word-motion forward n)
  (let ((w (evil-word-at-point)))
    (and w
         (let ((pat (string-append "\\b" (regexp-quote (buffer-substring (car w) (cdr w))) "\\b")))
           (set-search-query pat forward)
           (evil-search-motion pat forward n)))))

;; Text objects under an operator: `(evil-object "i" "word")`.
(define (evil-object kind obj)
  (let ((r (evil-object-range-typed kind obj)))
    (and r (< (cadr r) (caddr r))
         (list (if (equal? (car r) "line") "obj-line" "obj-char") (cadr r) (caddr r)))))

;; The range of a motion result: (list kind start end), kind "char" or
;; "line" (a line range runs from a line start to past the last line's
;; newline, or to the buffer end). `force` is "", "v" or "V".
(define (evil-line-range a b)
  (let ((s (line-start-pos a)) (le (line-end-pos b)))
    (list "line" s (if (< le (point-max)) (+ le 1) le))))
(define (evil-motion->range m force)
  (let* ((a0 (cadr m)) (b0 (caddr m))
         (a (min a0 b0)) (b (max a0 b0))
         (type (car m))
         (type (cond ((equal? force "V") (if (equal? type "obj-char") "obj-line!" "line"))
                     ((equal? force "v")
                      (cond ((equal? type "line") "exclusive!")
                            ((equal? type "inclusive") "exclusive!")
                            ((equal? type "obj-line") "obj-char")
                            ((equal? type "obj-char") "obj-char")
                            (else "inclusive")))
                     (else type))))
    (cond
      ((equal? type "obj-char") (list "char" a b))
      ((equal? type "obj-line") (list "line" a b))
      ((equal? type "obj-line!") (evil-line-range a (max a (- b 1))))
      ((equal? type "line") (evil-line-range a b))
      ((equal? type "inclusive")
       (list "char" a (if (< b (point-max)) (grapheme-forward b) b)))
      ((equal? type "exclusive!") (list "char" a b))
      ;; Exclusive, with Vim's `:help exclusive` rules: an end in column 0 of
      ;; a later line moves back to the end of the previous line; if the start
      ;; is also at/before its line's first non-blank, the motion turns
      ;; linewise (`d}` from a paragraph's first column deletes whole lines).
      ((and (> b a) (= b (line-start-pos b)) (> (line-of-pos b) (line-of-pos a)))
       (let ((b2 (line-end-pos (- b 1))))
         (if (<= a (evil-first-nonblank-pos a))
             (evil-line-range a b2)
             (list "char" a b2))))
      (else (list "char" a b)))))

;; Case / rot13 folds over a string.
(define (evil-rot13-char c)
  (let ((n (char->integer c)))
    (cond ((and (>= n 97) (<= n 122)) (integer->char (+ 97 (modulo (+ (- n 97) 13) 26))))
          ((and (>= n 65) (<= n 90))  (integer->char (+ 65 (modulo (+ (- n 65) 13) 26))))
          (else c))))
(define (evil-rot13 s) (list->string (map evil-rot13-char (string->list s))))

;; Replace [s, e) with (folder text), leaving point at `goto`.
(define (evil-fold-range s e folder goto)
  (when (< s e)
    (let* ((old (buffer-substring s e)) (new (folder old)))
      (when (not (equal? old new)) (replace-region s e new))))
  (goto-char goto))

;; Shift the lines of [s, e) one step right (dir > 0) or left: the region-
;; aware indent commands do the work (they skip blank lines, honor the
;; buffer's indent width and land on the first non-blank).
(define (evil-shift-lines s e dir)
  (set-region s (max s (- e 1)))
  (if (> dir 0) (indent-region) (outdent-region))
  (goto-char (evil-first-nonblank-pos s)))

;; User-defined operators: name → (lambda (kind start end) …).
(define *evil-user-operators* (hash))
(define (evil-define-operator name proc)
  (set! *evil-user-operators* (hash-insert *evil-user-operators* name proc)))

;; Built-in operators: name → (lambda (line? s e p) …), where line? is whether
;; the range is linewise and p is point before the operator ran. Consulted
;; before `evil-define-operator` entries, like the built-in motions.
(define *evil-builtin-operators* (hash))
(define (evil-builtin-operator name proc)
  (set! *evil-builtin-operators* (hash-insert *evil-builtin-operators* name proc)))

;; Apply operator `op` to [s, e) of kind "char"/"line".
(define (evil-apply-operator op kind s e)
  (let ((builtin (hash-try-get *evil-builtin-operators* op)))
    (cond
      ((and builtin (not (equal? op "yank")) (buffer-read-only?))
       (message "Buffer is read-only"))
      (builtin (builtin (equal? kind "line") s e (point)))
      (else
        (let ((user (hash-try-get *evil-user-operators* op)))
          (if user
              (user kind s e)
              (message (string-append "Unknown operator: " op))))))))

(evil-builtin-operator "delete"
  (lambda (line s e p)
    (if line
        (evil-delete-lines s e)
        (when (< s e) (kill-region-between s e) (evil-set-charwise)))))
(evil-builtin-operator "change"
  (lambda (line s e p)
    (if line
        (let* ((eof (and (= e (point-max))
                         (or (= e s) (not (equal? (buffer-substring (- e 1) e) "\n")))))
               (e2 (if eof e (- e 1))))
          (when (< s e2) (kill-region-between s e2) (evil-set-linewise))
          (goto-char s))
        (when (< s e) (kill-region-between s e) (evil-set-charwise)))
    (evil-insert-state)))
(evil-builtin-operator "yank"
  (lambda (line s e p)
    (when (< s e)
      (set-region s e) (kill-ring-save)
      (if line (evil-set-linewise) (evil-set-charwise))
      (goto-char (if (and line (= (line-of-pos p) (line-of-pos s))) p s)))))
(evil-builtin-operator "indent"   (lambda (line s e p) (evil-shift-lines s e 1)))
(evil-builtin-operator "outdent"  (lambda (line s e p) (evil-shift-lines s e -1)))
(evil-builtin-operator "reindent" (lambda (line s e p) (evil-reindent-lines s e)))
;; Case / rot13 folds: (name folder). Point stays put on a linewise range.
(for-each
 (lambda (row)
   (let ((folder (cadr row)))
     (evil-builtin-operator (car row)
                            (lambda (line s e p) (evil-fold-range s e folder (if line p s))))))
 (list (list "downcase" string-downcase)
       (list "upcase" string-upcase)
       (list "togglecase" string-toggle-case)
       (list "rot13" evil-rot13)))
(evil-builtin-operator "fill"
  (lambda (line s e p) (evil-fill-range (line-start-pos s) (line-end-pos (max s (- e 1))) #f)))
(evil-builtin-operator "fill-keep"
  (lambda (line s e p) (evil-fill-range (line-start-pos s) (line-end-pos (max s (- e 1))) #t)))
(evil-builtin-operator "comment" (lambda (line s e p) (evil-comment-lines s e)))

;; The entry point the editor dispatches for `{count}{op}{count}{motion}`.
(define (evil-operate op count force thunk)
  (set! *evil-motion-count* count)
  (set! *evil-op-name* op)
  (let ((m (thunk)))
    (set! *evil-motion-count* 0)
    ;; A failed motion (#f) aborts the whole command — `c` doesn't even enter
    ;; Insert — as in Vim.
    (when m
      (let ((r (evil-motion->range m force)))
        (evil-apply-operator op (car r) (cadr r) (caddr r))))))

;; An operator key in a Visual state: apply it to the selection, then leave
;; Visual (change enters Insert instead).
(define (evil-visual-operator op)
  (let* ((rb (region-beginning)) (re (region-end))
         (st (evil-state))
         (kind (if (equal? st "visual-line") "line" "char")))
    (when (and (>= rb 0) (< rb re))
      (if (equal? op "yank")
          ;; the live selection IS the range (Visual is inclusive in the core)
          (begin (kill-ring-save)
                 (if (equal? kind "line") (evil-set-linewise) (evil-set-charwise))
                 (goto-char rb))
          (evil-apply-operator op kind rb re)))
    (when (or (not (equal? op "change")) (buffer-read-only?)) (evil-normal-state))))

;; `=` — re-indent lines: structurally (tree-sitter indent queries, the Lisp
;; aligner) where the language has them, else to the previous line's indent.
(define (evil-reindent-lines s e)
  (reindent-lines (line-of-pos s) (line-of-pos (max s (- e 1)))))


;; --- the operator-pending keymap -------------------------------------------------
(define (evil-omap chord expr) (define-key "evil-operator" chord expr))
(for-each
 (lambda (b) (evil-omap (car b) (string-append "evil-motion \"" (cdr b) "\"")))
 (list (cons "h" "h") (cons "l" "l") (cons "space" "l") (cons "j" "j") (cons "k" "k")
       (cons "+" "+") (cons "-" "-") (cons "_" "_")
       (cons "w" "w") (cons "shift-w" "W") (cons "b" "b") (cons "shift-b" "B")
       (cons "e" "e") (cons "shift-e" "E") (cons "g e" "ge") (cons "g shift-e" "gE")
       (cons "0" "0") (cons "^" "^") (cons "$" "$") (cons "g _" "g_") (cons "|" "|")
       (cons "g g" "gg") (cons "shift-g" "G")
       (cons "{" "{") (cons "}" "}") (cons "(" "(") (cons ")" ")") (cons "%" "%")
       (cons "shift-h" "H") (cons "shift-m" "M") (cons "shift-l" "L")
       (cons ";" ";") (cons "," ",") (cons "n" "n") (cons "shift-n" "N")
       (cons "*" "*") (cons "#" "#")))
(evil-omap "f" "evil-motion-find \"f\" %c")
(evil-omap "shift-f" "evil-motion-find \"F\" %c")
(evil-omap "t" "evil-motion-find \"t\" %c")
(evil-omap "shift-t" "evil-motion-find \"T\" %c")
(evil-omap "/" "evil-op-search \"/\"")
(evil-omap "'" "evil-motion-mark %c #f")
(evil-omap "`" "evil-motion-mark %c #t")
(evil-omap "?" "evil-op-search \"?\"")
;; Text objects: `d i w`, `c a (`, … (and the visual `i w` selections below).
(for-each
 (lambda (to)
   (for-each
    (lambda (kind)
      (evil-omap (string-append kind " " (car to))
                 (string-append "evil-object \"" kind "\" \"" (cdr to) "\"")))
    (list "i" "a")))
 *evil-text-objects*)

;; Operator keys (normal state → operator-pending; visual → apply to selection).
(define (evil-bind-operator chord op)
  (define-key "evil-normal" chord (string-append "evil-operator \"" op "\"")))
(evil-bind-operator "d" "delete")
(evil-bind-operator "c" "change")
(evil-bind-operator "y" "yank")
(evil-bind-operator ">" "indent")
(evil-bind-operator "<" "outdent")
(evil-bind-operator "=" "reindent")
(evil-bind-operator "g u" "downcase")
(evil-bind-operator "g shift-u" "upcase")
(evil-bind-operator "g ~" "togglecase")
(evil-bind-operator "g ?" "rot13")
(evil-bind-operator "g q" "fill")
(evil-bind-operator "g w" "fill-keep")
(evil-bind-operator "g c" "comment")
(for-each
 (lambda (km)
   (define-keys km
     '(("=" "evil-visual-operator \"reindent\"")
       ("g u" "evil-visual-operator \"downcase\"")
       ("g shift-u" "evil-visual-operator \"upcase\"")
       ("g ~" "evil-visual-operator \"togglecase\"")
       ("g ?" "evil-visual-operator \"rot13\"")
       ("g c" "evil-visual-operator \"comment\""))))
 (list "evil-visual" "evil-visual-line"))

;; --- tree-sitter text objects and motions ---------------------------------------
;; af/if (function), ac/ic (class / type), aa/ia (argument / parameter), a/ / i/
;; (comment), and ]m [m ]M [M / ]f [f ]F [F (function starts / ends), ]] [[ ][
;; [] (class / section starts / ends). Built on the synchronous `ts-*` reads of
;; the buffer's syntax tree; the node kinds per language live in
;; `*evil-ts-kinds*` — extend it with `evil-ts-set-kinds`.

;; Group a flat list into k-element lists: (k s e k s e …) → ((k s e) …).
(define (evil-ts-group flat k)
  (let loop ((xs flat) (acc '()))
    (if (< (length xs) k)
        (reverse acc)
        (loop (list-tail xs k)
              (cons (let take ((ys xs) (i 0) (out '()))
                      (if (= i k) (reverse out) (take (cdr ys) (+ i 1) (cons (car ys) out))))
                    acc)))))
(define (evil-ts-triples flat) (evil-ts-group flat 3))   ; (kind start end)
(define (evil-ts-quads flat) (evil-ts-group flat 4))     ; (kind start end named?)
(define (evil-ts-pairs flat)
  (map (lambda (l) (cons (car l) (cadr l))) (evil-ts-group flat 2)))
(define (evil-named? q) (list-ref q 3))

;; Node kinds per category, with per-language overrides ("lang:category").
(define *evil-ts-kinds* (hash))
(define (evil-ts-set-kinds key kinds)
  (set! *evil-ts-kinds* (hash-insert *evil-ts-kinds* key kinds)))
(define (evil-ts-kinds category)
  (let ((specific (hash-try-get *evil-ts-kinds* (string-append (buffer-language) ":" category))))
    (if specific specific (or (hash-try-get *evil-ts-kinds* category) '()))))
(evil-ts-set-kinds "function"
  '("function_item" "function_definition" "function_declaration" "method_declaration"
    "method_definition" "func_literal" "function_expression" "arrow_function"
    "generator_function_declaration" "generator_function" "closure_expression"
    "lambda" "lambda_expression" "constructor_declaration" "method" "singleton_method"
    "function_signature_item" "fn_declaration" "local_function" "function"
    "test_declaration" "anonymous_function" "value_definition" "function_clause"))
(evil-ts-set-kinds "class"
  '("struct_item" "enum_item" "impl_item" "trait_item" "union_item" "mod_item"
    "class_definition" "class_declaration" "class" "interface_declaration"
    "type_alias_declaration" "enum_declaration" "struct_specifier" "class_specifier"
    "union_specifier" "enum_specifier" "namespace_definition" "type_declaration"
    "struct_declaration" "union_declaration" "opaque_declaration" "module"
    "record_declaration" "object_definition" "trait_definition" "class_body_declaration"))
(evil-ts-set-kinds "arguments"
  '("arguments" "argument_list" "parameters" "parameter_list" "formal_parameters"
    "type_arguments" "type_parameters" "closure_parameters" "lambda_parameters"
    "template_argument_list" "template_parameter_list" "function_parameters"
    "tuple_type" "type_parameter_list"))
(evil-ts-set-kinds "comment" '("comment" "line_comment" "block_comment" "doc_comment"))
(evil-ts-set-kinds "body"
  '("block" "body" "compound_statement" "statement_block" "function_body"
    "declaration_list" "class_body" "field_declaration_list" "enum_variant_list"
    "interface_body" "enum_body" "struct_body" "container_field_list"
    "field_declaration_list" "do_block" "block_statement"))
;; Lisps: every form is a `list`; functions/classes are recognized by head.
(evil-ts-set-kinds "scheme:function" '("list"))
(evil-ts-set-kinds "racket:function" '("list"))
(evil-ts-set-kinds "clojure:function" '("list_lit"))
(define *evil-lisp-function-heads*
  '("(define " "(define-" "(lambda " "(λ " "(defn " "(fn " "(defun " "(let " "(define(" ))
(define (evil-ts-lisp?) (member (buffer-language) '("scheme" "racket" "clojure")))
(define (evil-ts-function-node? n)
  (if (evil-ts-lisp?)
      (let ((head (buffer-substring (cadr n) (min (caddr n) (+ (cadr n) 9)))))
        (let loop ((hs *evil-lisp-function-heads*))
          (cond ((null? hs) #f)
                ((starts-with? head (car hs)) #t)
                (else (loop (cdr hs))))))
      #t))

;; The innermost node at `pos` of `category` (passing `ok?`), as (kind s e).
(define (evil-ts-enclosing pos category ok?)
  (let ((kinds (evil-ts-kinds category)))
    (let loop ((ns (evil-ts-triples (ts-ancestors pos))))
      (cond ((null? ns) #f)
            ((and (member (car (car ns)) kinds) (ok? (car ns))) (car ns))
            (else (loop (cdr ns)))))))
(define (evil-ts-any n) #t)

;; A range as a text-object result: linewise when it covers whole lines (from
;; its line's first non-blank to its line end), charwise otherwise.
(define (evil-ts-object-range s e)
  (let ((le (line-end-pos (max s (- e 1)))))
    (if (and (<= s (evil-first-nonblank-pos s)) (>= e le))
        (cons "line" (cons (line-start-pos s) (if (< le (point-max)) (+ le 1) le)))
        (cons "char" (cons s e)))))

;; The "inside" of a function/class node: its body child minus braces (or,
;; for a Lisp form, everything after the head and name).
(define (evil-ts-inner node)
  (let* ((s (cadr node)) (e (caddr node))
         (kids (evil-ts-quads (ts-children s e)))
         (bodies (evil-ts-kinds "body"))
         (body (let loop ((ks kids))
                 (cond ((null? ks) #f)
                       ((member (car (car ks)) bodies) (car ks))
                       (else (loop (cdr ks)))))))
    (cond
      (body
       (let* ((bs (cadr body)) (be (caddr body))
              (braced (member (buffer-substring bs (+ bs 1)) '("{" "(" "[")))
              (is (if braced (+ bs 1) bs))
              (ie (if braced (- be 1) be)))
         (evil-ts-trim-inner is ie)))
      ((evil-ts-lisp?)
       ;; (define (name args) body…) → the body forms
       (let ((named (filter evil-named? kids)))
         (if (> (length named) 2)
             (evil-ts-trim-inner (cadr (list-ref named 2)) (- e 1))
             #f)))
      (else #f))))
;; Shrink [s, e) past surrounding blanks; when it spans several lines, make it
;; the whole lines strictly inside (Vim `i{` style).
(define (evil-ts-trim-inner s e)
  (let* ((s2 (let loop ((i s))
               (if (and (< i e) (member (buffer-substring i (+ i 1)) '(" " "\t" "\n"))) (loop (+ i 1)) i)))
         (e2 (let loop ((i e))
               (if (and (> i s2) (member (buffer-substring (- i 1) i) '(" " "\t" "\n"))) (loop (- i 1)) i))))
    (and (< s2 e2)
         ;; linewise only when the body has whole lines to itself (the opener's
         ;; and closer's lines hold nothing of it)
         (if (and (> (line-of-pos s2) (line-of-pos s)) (< (line-of-pos e2) (line-of-pos e)))
             (let ((ls (line-start-pos s2)) (le (line-end-pos e2)))
               (cons "line" (cons ls (if (< le (point-max)) (+ le 1) le))))
             (cons "char" (cons s2 e2))))))

;; af / if, ac / ic.
(define (evil-ts-object category inner)
  (let ((n (evil-ts-enclosing (point) category
                              (if (equal? category "function") evil-ts-function-node? evil-ts-any))))
    (and n
         (if inner
             (evil-ts-inner n)
             (evil-ts-object-range (cadr n) (caddr n))))))

;; aa / ia — the argument / parameter under point: its node (inner), plus the
;; separating comma and blanks after it — or, for the last one, before it.
(define (evil-ts-argument inner)
  (let* ((p (point))
         (lisp (evil-ts-lisp?))
         (container (if lisp
                        (evil-ts-enclosing p "function" (lambda (n) #t))
                        (evil-ts-enclosing p "arguments" evil-ts-any)))
         (container (or container (and lisp (evil-ts-lisp-list p)))))
    (and container
         (let* ((kids (filter evil-named?
                              (evil-ts-quads (ts-children (cadr container) (caddr container)))))
                ;; a Lisp form's first element is the operator, not an argument
                (args (if (and lisp (pair? kids)) (cdr kids) kids)))
           (let loop ((as args) (prev #f))
             (cond
               ((null? as) #f)
               ((or (<= p (caddr (car as))) (null? (cdr as)))
                (let* ((a (car as)) (s (cadr a)) (e (caddr a))
                       (next (and (pair? (cdr as)) (cadr as))))
                  (cond
                    (inner (cons "char" (cons s e)))
                    (next (cons "char" (cons s (cadr next))))
                    (prev (cons "char" (cons (caddr prev) e)))
                    (else (cons "char" (cons s e))))))
               (else (loop (cdr as) (car as)))))))))
(define (evil-ts-lisp-list p)
  (let loop ((ns (evil-ts-triples (ts-ancestors p))))
    (cond ((null? ns) #f)
          ((member (car (car ns)) '("list" "list_lit" "vector")) (car ns))
          (else (loop (cdr ns))))))

;; a/ / i/ — the comment under point; `a/` takes a run of adjacent line
;; comments (linewise), `i/` the text inside the comment markers.
(define (evil-ts-comment inner)
  (let ((n (evil-ts-enclosing (point) "comment" evil-ts-any)))
    (and n
         (let ((s (cadr n)) (e (caddr n)))
           (if inner
               (let* ((text (buffer-substring s e))
                      (lead (let loop ((i s))
                              (if (and (< i e)
                                       (member (buffer-substring i (+ i 1))
                                               '("/" "*" "#" ";" "-" "!" " " "\t" "%")))
                                  (loop (+ i 1))
                                  i)))
                      (tail (let loop ((i e))
                              (if (and (> i lead)
                                       (member (buffer-substring (- i 1) i)
                                               '("/" "*" " " "\t" "\n" "#" "|")))
                                  (loop (- i 1))
                                  i))))
                 (and (< lead tail) (cons "char" (cons lead tail))))
               ;; extend over adjacent comment-only lines
               (let* ((first (let loop ((ls (line-start-pos s)))
                               (if (and (> ls 0) (evil-ts-comment-line? (line-start-pos (- ls 1))))
                                   (loop (line-start-pos (- ls 1)))
                                   ls)))
                      (last (let loop ((le (line-end-pos e)))
                              (if (and (< (+ le 1) (point-max)) (evil-ts-comment-line? (+ le 1)))
                                  (loop (line-end-pos (+ le 1)))
                                  le))))
                 (if (and (<= s (evil-first-nonblank-pos s)) (>= (line-end-pos (max s (- e 1))) (- e 0)))
                     (cons "line" (cons first (if (< last (point-max)) (+ last 1) last)))
                     (cons "char" (cons s e)))))))))
;; Is the line at `ls` only a comment (its first non-blank starts a comment node)?
(define (evil-ts-comment-line? ls)
  (let ((fnb (evil-first-nonblank-pos ls)))
    (and (< fnb (line-end-pos ls))
         (let ((n (evil-ts-enclosing fnb "comment" evil-ts-any)))
           (and n (= (cadr n) fnb))))))

;; Motions: the n-th node start / end of `category` after / before point.
;; The nearest spot past `p` in direction `forward` (a linear scan, no sort).
(define (evil-nearest-spot spots p forward)
  (let loop ((ss spots) (best #f))
    (if (null? ss)
        best
        (let ((x (car ss)))
          (loop (cdr ss)
                (if (if forward
                        (and (> x p) (or (not best) (< x best)))
                        (and (< x p) (or (not best) (> x best))))
                    x
                    best))))))
(define (evil-ts-motion-target category forward ends n)
  (let* ((kinds (evil-ts-kinds category))
         (ranges (filter (lambda (r) (or (not (equal? category "function"))
                                         (evil-ts-function-node? (list "" (car r) (cdr r)))))
                         (evil-ts-pairs (ts-ranges-of-kinds kinds))))
         (spots (map (lambda (r) (if ends (max (car r) (- (cdr r) 1)) (car r))) ranges)))
    (let loop ((p (point)) (k n))
      (if (<= k 0)
          p
          (let ((next (evil-nearest-spot spots p forward)))
            (if next (loop next (- k 1)) (if (= k n) #f p)))))))
(define (evil-ts-goto category forward ends extend)
  (let ((tg (evil-ts-motion-target category forward ends (evil-count))))
    (if tg
        (if extend (select-to tg) (goto-char tg))
        (message (string-append "No " (if forward "next " "previous ") category)))))
(define (evil-next-function-start)      (evil-ts-goto "function" #t #f #f))
(define (evil-previous-function-start)  (evil-ts-goto "function" #f #f #f))
(define (evil-next-function-end)        (evil-ts-goto "function" #t #t #f))
(define (evil-previous-function-end)    (evil-ts-goto "function" #f #t #f))
(define (evil-next-class-start)         (evil-ts-goto "class" #t #f #f))
(define (evil-previous-class-start)     (evil-ts-goto "class" #f #f #f))
(define (evil-next-class-end)           (evil-ts-goto "class" #t #t #f))
(define (evil-previous-class-end)       (evil-ts-goto "class" #f #t #f))
(define (evil-next-class-start-visual)     (evil-ts-goto "class" #t #f #t))
(define (evil-previous-class-start-visual) (evil-ts-goto "class" #f #f #t))
(define (evil-next-class-end-visual)       (evil-ts-goto "class" #t #t #t))
(define (evil-previous-class-end-visual)   (evil-ts-goto "class" #f #t #t))
(define (evil-next-function-start-visual)     (evil-ts-goto "function" #t #f #t))
(define (evil-previous-function-start-visual) (evil-ts-goto "function" #f #f #t))
(define (evil-next-function-end-visual)       (evil-ts-goto "function" #t #t #t))
(define (evil-previous-function-end-visual)   (evil-ts-goto "function" #f #t #t))
;; As operator motions: exclusive to a start, inclusive to an end.
(define (evil-ts-motion category forward ends)
  (let ((tg (evil-ts-motion-target category forward ends (evil-mcount))))
    (and tg (evil-mres (if ends "inclusive" "exclusive") tg))))

;; --- ]d / [d — diagnostics ----------------------------------------------------
;; The n-th LSP diagnostic after / before point (records "line\tcol\t…").
(define (evil-diagnostic-positions)
  (map (lambda (rec)
         (let ((f (split-many rec "\t")))
           (pos-at-char-column (string->number (car f)) (string->number (cadr f)))))
       (diagnostics)))
(define (evil-diagnostic-goto forward)
  (let ((spots (evil-diagnostic-positions)))
    (let loop ((p (point)) (k (evil-count)) (moved #f))
      (let ((next (and (> k 0) (evil-nearest-spot spots p forward))))
        (cond (next (loop next (- k 1) #t))
              (moved (goto-char p))
              (else (message (if forward "No more diagnostics below" "No more diagnostics above"))))))))
(define (evil-next-diagnostic)     (evil-diagnostic-goto #t))
(define (evil-previous-diagnostic) (evil-diagnostic-goto #f))

;; --- gc — comment operator (vim-commentary) -------------------------------------
;; Toggle line comments over [s, e): when every non-blank line is commented,
;; uncomment them all; otherwise comment them all at the shallowest indent.
;; The toggle, the per-language leader table and the buffer-local
;; "comment-string" override are shared with M-; (comment-lines in core.scm).
(define (evil-comment-lines s e)
  (goto-char (evil-first-nonblank-pos (comment-lines s e))))

;; --- C-a / C-x — increment / decrement the number at or after the cursor ------
;; Decimal (with a leading `-`), hex `0x…` (case and width kept) and binary
;; `0b…`; a count adds that much. Visual: every selected line's first number
;; (g C-a: progressively, 1×count, 2×count, …).
(define *evil-number-re* "0[xX][0-9a-fA-F]+|0[bB][01]+|-?[0-9]+")
(define (evil-format-radix n radix upper)
  (let ((s (number->string n radix)))
    (if upper (string-upcase s) s)))
(define (evil-pad-left s width)
  (let ((pad (- width (string-length s))))
    (if (> pad 0) (string-append (string-repeat "0" pad) s) s)))
;; The new text for number `text` plus `delta`.
(define (evil-number-add text delta)
  (cond
    ((or (starts-with? text "0x") (starts-with? text "0X"))
     (let* ((digits (substring text 2 (string-length text)))
            (upper (let loop ((cs (string->list digits)))
                     (cond ((null? cs) #f)
                           ((and (char>=? (car cs) #\A) (char<=? (car cs) #\F)) #t)
                           (else (loop (cdr cs))))))
            (width (string-length digits))
            (modulus (expt 16 width))
            (v (modulo (+ (string->number digits 16) delta) (max modulus (expt 16 8)))))
       (string-append (substring text 0 2) (evil-pad-left (evil-format-radix v 16 upper) width))))
    ((or (starts-with? text "0b") (starts-with? text "0B"))
     (let* ((digits (substring text 2 (string-length text)))
            (v (max 0 (+ (string->number digits 2) delta))))
       (string-append (substring text 0 2)
                      (evil-pad-left (evil-format-radix v 2 #f) (string-length digits)))))
    (else (number->string (+ (string->number text) delta)))))
;; The number at or after `pos` on its line: (start . end), or #f. A `-` only
;; counts as a sign when it doesn't follow a word character (`x-1` is 1).
(define (evil-number-at pos)
  (let* ((ls (line-start-pos pos)) (le (line-end-pos pos)))
    (let loop ((m (buffer-regex-matches *evil-number-re* ls le)))
      (cond ((or (null? m) (null? (cdr m))) #f)
            ((> (cadr m) pos)
             (let* ((s (car m)) (e (cadr m))
                    (s (if (and (equal? (buffer-substring s (+ s 1)) "-") (> s ls)
                                (evil-word-char-pos? (- s 1)))
                           (+ s 1) s)))
               (cons s e)))
            (else (loop (cddr m)))))))
(define (evil-increment-by delta)
  (let ((r (evil-number-at (point))))
    (if (not r)
        (message "No number on this line")
        (let* ((s (car r)) (e (cdr r))
               (new (evil-number-add (buffer-substring s e) delta)))
          (replace-region s e new)
          (goto-char (+ s (- (utf8-length new) 1)))))))
(define (evil-increment) (evil-increment-by (evil-count)))
(define (evil-decrement) (evil-increment-by (- 0 (evil-count))))
;; Visual: each selected line's first number at/after the selection start.
(define (evil-visual-increment-by step progressive)
  (let ((rb (region-beginning)) (re (region-end)))
    (when (and (>= rb 0) (< rb re))
      (let loop ((ln (line-of-pos (max rb (- re 1)))) (edits '()))
        (if (>= ln (line-of-pos rb))
            (let* ((ls (pos-at-char-column ln 0))
                   (r (evil-number-at (if (= ln (line-of-pos rb)) rb ls)))
                   (r (and r (= (line-of-pos (car r)) ln) r)))
              (loop (- ln 1) (if r (cons r edits) edits)))
            ;; edits are top-down; apply bottom-up so offsets hold
            (let go ((es (reverse edits)) (k (length edits)))
              (when (pair? es)
                (let* ((r (car es))
                       (delta (if progressive (* step k) step)))
                  (replace-region (car r) (cdr r) (evil-number-add (buffer-substring (car r) (cdr r)) delta)))
                (go (cdr es) (- k 1))))))
        (goto-char rb)))
  (evil-normal-state))
(define (evil-visual-increment)             (evil-visual-increment-by (evil-count) #f))
(define (evil-visual-decrement)             (evil-visual-increment-by (- 0 (evil-count)) #f))
(define (evil-visual-increment-progressive) (evil-visual-increment-by (evil-count) #t))
(define (evil-visual-decrement-progressive) (evil-visual-increment-by (- 0 (evil-count)) #t))

;; Visual-mode change (charwise selection's exact range) and case folding. Case
;; ops work the region text directly (builtins only) rather than via editing.scm.
(define (evil-visual-change)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      (begin (kill-region) (evil-set-charwise) (evil-insert-state))))
(define (evil-visual-fold-case folder)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((s (region-beginning)) (e (region-end)))
        (when (and (>= s 0) (< s e))
          (replace-region s e (folder (buffer-substring s e)))
          ;; Vim parks the cursor at the start of the folded selection.
          (goto-char s))))
  (evil-normal-state))
(define (evil-visual-downcase)    (evil-visual-fold-case string-downcase))    ; u
(define (evil-visual-upcase)      (evil-visual-fold-case string-upcase))      ; U
(define (evil-visual-toggle-case) (evil-visual-fold-case string-toggle-case)) ; ~
;; Visual-LINE change: drop the whole-line selection, then open a fresh line in
;; its place and insert (the selection already spans entire lines).
(define (evil-visual-line-change)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      ;; At EOF the kill already leaves an empty last line: insert there instead of
      ;; opening another one above it.
      (let ((eof (evil-visual-line-eof-start)))
        (kill-region) (evil-set-linewise)
        (if eof (evil-insert-state) (evil-open-above)))))

;; Visual `>` / `<` — shift the selected lines one indent step. Vim drops back to
;; Normal after a single shift (`3>` repeats instead, which the count prefix now
;; handles), so these end in normal state.
(define (evil-visual-indent)
  (if (buffer-read-only?) (message "Buffer is read-only") (indent-region))
  (evil-normal-state))
(define (evil-visual-outdent)
  (if (buffer-read-only?) (message "Buffer is read-only") (outdent-region))
  (evil-normal-state))

;; Visual `J` — join every selected line into one, collapsing each newline plus
;; the following indentation to a single space (vim `J` over a selection). One
;; replace-region over the whole selected line span, computed from the snapshot.
(define (evil-visual-join)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((rb (region-beginning)) (re (region-end)))
        (when (and (>= rb 0) (< rb re))
          (let* ((s (line-start-pos rb))
                 (e (line-end-pos (max rb (- re 1)))))
            (when (< s e)
              (replace-region s e
                (replace-regexp-in-string "\n[ \t]*" " " (buffer-substring s e)))
              (goto-char s))))))
  (evil-normal-state))

;; Visual `r<char>` — overwrite EVERY character of the selection with the typed
;; char (vim). Newlines are preserved, so a multi-line selection keeps its
;; shape. Armed through the same `read-char` capture as normal-state `r`.
(define (evil-visual-replace-dispatch ch)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((rb (region-beginning)) (re (region-end)))
        (when (and (>= rb 0) (< rb re))
          (replace-region rb re
            (list->string
             (map (lambda (c) (if (equal? c #\newline) c (car (string->list ch))))
                  (string->list (buffer-substring rb re)))))
          (goto-char rb))))
  (evil-normal-state))
(define (evil-visual-replace-char)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      (read-char "r-" 'evil-visual-replace-dispatch)))
;; Block-wise `r` overwrites only the rectangle, not the stream between its
;; corners (the core walks the block's columns).
(define (evil-block-replace-dispatch ch) (evil-block-replace ch))
(define (evil-block-replace-char)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") (evil-normal-state))
      (read-char "r-" 'evil-block-replace-dispatch)))

;; Visual `l` stops on the line's last char (Vim), so repeated `l` can't creep
;; onto the line break and make `d` join lines. `$` still reaches it.
(define (evil-visual-forward-char)
  (let ((p (point)))
    (when (< (grapheme-forward p) (line-end-pos p)) (forward-char))))

;; The three Visual keymaps (charwise, linewise, blockwise), for bindings they
;; all share.
(define *evil-visual-maps* '("evil-visual" "evil-visual-line" "evil-visual-block"))

