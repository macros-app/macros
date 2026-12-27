;; requires: core folding bookmarks narrow org-core
;; Org-mode tables, table formulas, babel execution, inline images, and LaTeX preview.

;; ===========================================================================
;; Layer 5a — table alignment
;; ===========================================================================
(define (org--table-bounds L)
  (let ((lines (org--lines)))
    (let ((n (length lines)))
      (if (or (>= L n) (not (org--table-line? (nth lines L))))
          #f
          (let ((s (let up ((i L)) (if (and (>= i 0) (org--table-line? (nth lines i))) (up (- i 1)) (+ i 1))))
                (e (let dn ((i L)) (if (and (< i n) (org--table-line? (nth lines i))) (dn (+ i 1)) (- i 1)))))
            (list s e))))))

(define (org--cell cells c) (if (< c (length cells)) (nth cells c) ""))
(define (org--max-cols parsed)
  (let loop ((ps parsed) (m 0))
    (cond ((null? ps) m)
          ((car (car ps)) (loop (cdr ps) m))
          (else (loop (cdr ps) (max m (length (cdr (car ps)))))))))
(define (org--col-width parsed c)
  (let loop ((ps parsed) (m 1))
    (cond ((null? ps) m)
          ((car (car ps)) (loop (cdr ps) m))
          (else (loop (cdr ps) (max m (string-length (org--cell (cdr (car ps)) c))))))))
(define (org--col-widths parsed ncols)
  (let loop ((c 0) (acc '()))
    (if (>= c ncols) (reverse acc) (loop (+ c 1) (cons (org--col-width parsed c) acc)))))
(define (org--pad-cells cells widths)
  (let loop ((ws widths) (c 0) (acc '()))
    (if (null? ws)
        (reverse acc)
        (loop (cdr ws) (+ c 1) (cons (org--pad (org--cell cells c) (car ws)) acc)))))
(define (org--data-row cells widths)
  (string-append "| " (string-join (org--pad-cells cells widths) " | ") " |"))
(define (org--sep-row widths)
  (string-append "|" (string-join (map (lambda (w) (string-repeat "-" (+ w 2))) widths) "+") "|"))
(define (org--format-table rows)
  (let* ((parsed (map (lambda (l) (cons (org--table-sep? l) (org--table-cells l))) rows))
         (ncols (org--max-cols parsed))
         (widths (org--col-widths parsed ncols)))
    (map (lambda (p) (if (car p) (org--sep-row widths) (org--data-row (cdr p) widths))) parsed)))

;; Re-align the table at point (also bound on C-c C-c inside a table).
(define-command (org-table-align)
  (let ((b (org--table-bounds (buffer-line))))
    (if (not b)
        (message "Not in a table")
        (org--replace-line-range (nth b 0) (nth b 1)
          (org--format-table (org--slice (org--lines) (nth b 0) (nth b 1)))))))

;; --- interactive table editing (cell nav, row/column ops) -------------------
;; Byte positions of every '|' (ASCII 124) in a row.
(define (org--pipe-positions line)
  (let loop ((chars (string->list line)) (byte 0) (acc '()))
    (cond ((null? chars) (reverse acc))
          ((= (char->integer (car chars)) 124) (loop (cdr chars) (+ byte 1) (cons byte acc)))
          (else (loop (cdr chars) (+ byte (char-bytes (car chars))) acc)))))

;; Which cell (0-based) the byte-column `col` falls in, on a table row.
(define (org--cell-index-at line col)
  (let ((m (length (filter (lambda (p) (< p col)) (org--pipe-positions line)))))
    (max 0 (- m 1))))

;; A string of n '|' — i.e. an empty row with n-1 cells (org--format-table pads it).
(define (org--pipes n) (string-repeat "|" n))

;; Column count of a table slice (its widest data row).
(define (org--table-ncols slice)
  (org--max-cols (map (lambda (l) (cons (org--table-sep? l) (org--table-cells l))) slice)))

;; Total bytes (incl. newlines) of rows[0..idx).
(define (org--rows-byte-prefix rows idx)
  (let loop ((rs rows) (i 0) (acc 0))
    (if (or (null? rs) (>= i idx)) acc
        (loop (cdr rs) (+ i 1) (+ acc (utf8-length (car rs)) 1)))))

;; Point column (byte offset within its line).
(define (org--point-col)
  (- (point) (org--line-start (buffer-line))))

;; Replace the table [start..end] with `formatted`, then put point at the start of
;; cell `col` on formatted row index `row` (cell content begins 2 bytes past the
;; row's `col`-th pipe: the "| " prefix). Lines before `start` are untouched, so
;; the start byte is stable across the replace.
(define (org--retab-goto start end formatted row col)
  (let* ((base (org--line-start start))
         (rowline (nth formatted row))
         (pipes (org--pipe-positions rowline))
         (cellpos (if (< col (length pipes)) (+ (nth pipes col) 2) (utf8-length rowline)))
         (target (+ base (org--rows-byte-prefix formatted row) cellpos)))
    (org--replace-line-range start end formatted)
    (goto-char target)))

;; Index of the next / previous non-separator row in `slice` from index `from`
;; (exclusive), or #f.
(define (org--next-data-row slice from)
  (let ((n (length slice)))
    (let loop ((i (+ from 1)))
      (cond ((>= i n) #f)
            ((org--table-sep? (nth slice i)) (loop (+ i 1)))
            (else i)))))
(define (org--prev-data-row slice from)
  (let loop ((i (- from 1)))
    (cond ((< i 0) #f)
          ((org--table-sep? (nth slice i)) (loop (- i 1)))
          (else i))))

;; Cells of `line` padded to exactly `ncols` (missing trailing cells become "").
(define (org--cells-pad line ncols)
  (let ((cells (org--table-cells line)))
    (let loop ((i 0) (acc '()))
      (if (>= i ncols) (reverse acc) (loop (+ i 1) (cons (org--cell cells i) acc))))))
(define (org--list-set lst i v)
  (let loop ((l lst) (k 0) (acc '()))
    (cond ((null? l) (reverse acc))
          ((= k i) (loop (cdr l) (+ k 1) (cons v acc)))
          (else (loop (cdr l) (+ k 1) (cons (car l) acc))))))
(define (org--list-swap lst i j)
  (org--list-set (org--list-set lst i (nth lst j)) j (nth lst i)))
(define (org--row-from-cells cells)
  (string-append "| " (string-join cells " | ") " |"))

;; TAB — re-align and move to the next cell (creating a new row past the last).
(define-command (org-table-next-cell)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (line (org--line-text L)) (sep? (org--table-sep? line))
             (col (if sep? -1 (org--cell-index-at line (org--point-col)))))
        (if (and (not sep?) (< col (- ncols 1)))
            (org--retab-goto start end (org--format-table slice) ridx (+ col 1))
            (let ((nxt (org--next-data-row slice ridx)))
              (if nxt
                  (org--retab-goto start end (org--format-table slice) nxt 0)
                  (let* ((slice2 (append slice (list (org--pipes (+ ncols 1)))))
                         (formatted2 (org--format-table slice2)))
                    (org--retab-goto start end formatted2 (- (length formatted2) 1) 0)))))))))

;; S-TAB — re-align and move to the previous cell.
(define-command (org-table-prev-cell)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (line (org--line-text L)) (sep? (org--table-sep? line))
             (col (if sep? ncols (org--cell-index-at line (org--point-col)))))
        (if (and (not sep?) (> col 0))
            (org--retab-goto start end (org--format-table slice) ridx (- col 1))
            (let ((prv (org--prev-data-row slice ridx)))
              (when prv
                (org--retab-goto start end (org--format-table slice) prv (- ncols 1)))))))))

;; RET — re-align and move to the first cell of the next row (creating one).
(define-command (org-table-next-row)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (nxt (org--next-data-row slice ridx)))
        (if nxt
            (org--retab-goto start end (org--format-table slice) nxt 0)
            (let* ((slice2 (append slice (list (org--pipes (+ ncols 1)))))
                   (formatted2 (org--format-table slice2)))
              (org--retab-goto start end formatted2 (- (length formatted2) 1) 0)))))))

;; Swap the current column with its neighbour (data rows only); keep point in it.
(define (org--table-move-column delta)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (col (org--cell-index-at (org--line-text L) (org--point-col)))
             (other (+ col delta)))
        (when (and (>= other 0) (< other ncols))
          (let ((swapped (map (lambda (l)
                                (if (org--table-sep? l) l
                                    (org--row-from-cells
                                     (org--list-swap (org--cells-pad l ncols) col other))))
                              slice)))
            (org--retab-goto start end (org--format-table swapped) ridx other)))))))
(define-command (org-table-move-column-right) (org--table-move-column 1))
(define-command (org-table-move-column-left)  (org--table-move-column -1))

;; Swap the current data row with the next / previous data row; keep point in it.
(define (org--table-move-row finder)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start)))
        (when (not (org--table-sep? (org--line-text L)))
          (let ((other (finder slice ridx)))
            (when other
              (let ((col (org--cell-index-at (org--line-text L) (org--point-col))))
                (org--retab-goto start end
                  (org--format-table (org--list-swap slice ridx other)) other col)))))))))
(define-command (org-table-move-row-down) (org--table-move-row org--next-data-row))
(define-command (org-table-move-row-up)   (org--table-move-row org--prev-data-row))

;; Insert / delete a column at point.
(define-command (org-table-insert-column)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (col (org--cell-index-at (org--line-text L) (org--point-col))))
        (let ((grown (map (lambda (l)
                            (if (org--table-sep? l) l
                                (let* ((cells (org--cells-pad l ncols))
                                       (head (org--slice cells 0 (- col 1)))
                                       (tail (org--slice cells col (- ncols 1))))
                                  (org--row-from-cells (append head (list "") tail)))))
                          slice)))
          (org--retab-goto start end (org--format-table grown) ridx col))))))
(define-command (org-table-delete-column)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (col (org--cell-index-at (org--line-text L) (org--point-col))))
        (when (> ncols 1)
          (let ((shrunk (map (lambda (l)
                               (if (org--table-sep? l) l
                                   (org--row-from-cells
                                    (filter (lambda (x) (not (eq? x 'drop)))
                                      (let loop ((cs (org--cells-pad l ncols)) (i 0) (acc '()))
                                        (if (null? cs) (reverse acc)
                                            (loop (cdr cs) (+ i 1)
                                                  (cons (if (= i col) 'drop (car cs)) acc))))))))
                             slice)))
            (org--retab-goto start end (org--format-table shrunk) ridx
                             (min col (- ncols 2)))))))))

;; Insert a new empty row below / delete the current row.
(define-command (org-table-insert-row)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (ncols (org--table-ncols slice))
             (before (org--slice slice 0 ridx))
             (after  (org--slice slice (+ ridx 1) (- (length slice) 1)))
             (rows (append before (list (org--pipes (+ ncols 1))) after)))
        (org--retab-goto start end (org--format-table rows) (+ ridx 1) 0)))))
(define-command (org-table-delete-row)
  (let* ((L (buffer-line)) (b (org--table-bounds L)))
    (when b
      (let* ((start (nth b 0)) (end (nth b 1))
             (slice (org--slice (org--lines) start end))
             (ridx (- L start))
             (before (org--slice slice 0 (- ridx 1)))
             (after  (org--slice slice (+ ridx 1) (- (length slice) 1)))
             (rows (append before after)))
        (if (null? rows)
            (org--replace-line-range start end (list ""))
            (org--retab-goto start end (org--format-table rows)
                             (min ridx (- (length rows) 1)) 0))))))

;; Context-sensitive dispatchers: table action when in a table, else the
;; heading / default action (mirrors Org's overloaded TAB / RET / M-arrows).
(define (org--in-table?) (org--table-line? (org--line-text (buffer-line))))
(define (org--on-heading?) (and (org--heading-level (org--line-text (buffer-line))) #t))
(define (org-tab)        (if (org--in-table?) (org-table-next-cell) (org-cycle)))
(define (org-shift-tab)  (if (org--in-table?) (org-table-prev-cell) (org-global-cycle)))

;; Whether RET at byte column `col` of table line `line` should insert a plain
;; newline instead of jumping to the next row: point at end of line (nothing
;; but whitespace after it) or still in the leading indentation. This is
;; org.el's `org-return` escape hatch — it's how you add a fresh line below a
;; row (type the `|` and go) or break out of a table, instead of being
;; trapped cycling through rows.
(define (org--return-escapes? line col)
  (or (>= (string-match "^[ \t]*$" (byte-drop line col)) 0)
      (>= (string-match "^[ \t]*$" (byte-take line col)) 0)))

(define (org-return)
  (if (and (org--in-table?)
           (not (org--return-escapes? (org--line-text (buffer-line)) (org--point-col))))
      (org-table-next-row)
      (newline)))
;; M-arrows act on the table column/row, else on the heading *at point* — never on
;; an enclosing heading from body text (Emacs leaves plain body alone).
(define (org-meta-right)
  (cond ((org--in-table?) (org-table-move-column-right))
        ((org--list-line-prefix (org--line-text (buffer-line))) (org-indent-item))
        ((org--on-heading?) (org-demote)) (else #f)))
(define (org-meta-left)
  (cond ((org--in-table?) (org-table-move-column-left))
        ((org--list-line-prefix (org--line-text (buffer-line))) (org-outdent-item))
        ((org--on-heading?) (org-promote)) (else #f)))
(define (org-meta-up)
  (cond ((org--in-table?) (org-table-move-row-up)) ((org--on-heading?) (org-move-subtree-up)) (else #f)))
(define (org-meta-down)
  (cond ((org--in-table?) (org-table-move-row-down)) ((org--on-heading?) (org-move-subtree-down)) (else #f)))

;; C-k — like Emacs `org-kill-line`. On a collapsed heading the visible "line"
;; spans the whole folded subtree, so kill from point through the subtree's end
;; (Emacs leaves the empty heading line, like plain kill-line). Everywhere else
;; this is the ordinary kill-line (kill to end of line).
(define-command (org-kill-line)
  (let* ((L (buffer-line)) (line (org--line-text L)) (lvl (org--heading-level line)))
    (if (and lvl (not (eq? (org--heading-state L) 'subtree)))
        (let* ((headings (org--headings)) (total (org--total-lines))
               (E (org--subtree-end L lvl headings total))
               (s (point))
               (e (+ (org--line-start E) (utf8-length (org--line-text E)))))
          (if (> e s) (kill-region-between s e) (kill-line)))
        (kill-line))))


;; ===========================================================================
;; Layer 7i — table formulas (#+TBLFM:)
;; ===========================================================================
;; A small arithmetic evaluator (+ - * / parens, unary minus) over a tokenized
;; expression, driven by shunting-yard → RPN. Field references ($C, @R$C) are
;; substituted with their numeric values (wrapped in parens) before evaluation.
(define (org--char->str ch) (list->string (list ch)))
(define (org--digit-char? ch) (let ((cp (char->integer ch))) (or (and (>= cp 48) (<= cp 57)) (= cp 46))))
(define (org--op-char? ch)
  (let ((cp (char->integer ch))) (or (= cp 43) (= cp 45) (= cp 42) (= cp 47) (= cp 40) (= cp 41))))
(define (org--ws-char? ch) (let ((cp (char->integer ch))) (or (= cp 32) (= cp 9))))

(define (org--tokenize s)
  (let loop ((chars (string->list s)) (acc '()) (cur ""))
    (cond
      ((null? chars) (reverse (if (equal? cur "") acc (cons cur acc))))
      (else
       (let ((ch (car chars)) (rest (cdr chars)) (flushed (if (equal? cur "") acc (cons cur acc))))
         (cond
           ((org--digit-char? ch) (loop rest acc (string-append cur (org--char->str ch))))
           ((org--op-char? ch) (loop rest (cons (org--char->str ch) flushed) ""))
           ((org--ws-char? ch) (loop rest flushed ""))
           (else (loop rest acc (string-append cur (org--char->str ch))))))))))

(define (org--num-tok? t) (and (string->number t) #t))
(define (org--op-tok? t)
  (or (equal? t "+") (equal? t "-") (equal? t "*") (equal? t "/") (equal? t "u-")))
(define (org--prec op)
  (cond ((or (equal? op "+") (equal? op "-")) 1)
        ((or (equal? op "*") (equal? op "/")) 2)
        ((equal? op "u-") 3) (else 0)))

(define (org--to-rpn tokens)
  (let loop ((ts tokens) (prev #f) (out '()) (ops '()))
    (cond
      ((null? ts) (append (reverse out) ops))
      (else
       (let ((t (car ts)))
         (cond
           ((org--num-tok? t) (loop (cdr ts) t (cons t out) ops))
           ((equal? t "(") (loop (cdr ts) t out (cons t ops)))
           ((equal? t ")")
            (let pop ((o ops) (acc out))
              (cond ((null? o) (loop (cdr ts) t acc '()))
                    ((equal? (car o) "(") (loop (cdr ts) t acc (cdr o)))
                    (else (pop (cdr o) (cons (car o) acc))))))
           ((or (equal? t "+") (equal? t "-") (equal? t "*") (equal? t "/"))
            (let* ((unary (and (or (equal? t "-") (equal? t "+"))
                               (or (not prev) (equal? prev "(") (org--op-tok? prev))))
                   (tok (cond ((and unary (equal? t "-")) "u-")
                              ((and unary (equal? t "+")) "u+")
                              (else t))))
              (if (equal? tok "u+")
                  (loop (cdr ts) t out ops)
                  (let pop ((o ops) (acc out))
                    (cond ((and (not (null? o)) (not (equal? (car o) "("))
                                (not (equal? tok "u-"))
                                (>= (org--prec (car o)) (org--prec tok)))
                           (pop (cdr o) (cons (car o) acc)))
                          (else (loop (cdr ts) t acc (cons tok o))))))))
           (else (loop (cdr ts) t out ops))))))))

(define (org--apply-op op a b)
  (cond ((equal? op "+") (+ a b)) ((equal? op "-") (- a b)) ((equal? op "*") (* a b))
        ((equal? op "/") (if (= b 0) 0 (/ (* 1.0 a) (* 1.0 b)))) (else 0)))
(define (org--eval-rpn rpn)
  (let loop ((ts rpn) (stack '()))
    (cond
      ((null? ts) (if (null? stack) 0 (car stack)))
      (else
       (let ((t (car ts)))
         (cond
           ((equal? t "u-") (loop (cdr ts) (cons (- 0 (car stack)) (cdr stack))))
           ((org--op-tok? t)
            (let ((b (car stack)) (a (car (cdr stack))) (rest (cdr (cdr stack))))
              (loop (cdr ts) (cons (org--apply-op t a b) rest))))
           (else (loop (cdr ts) (cons (string->number t) stack)))))))))
(define (org--eval-arith expr) (org--eval-rpn (org--to-rpn (org--tokenize expr))))

;; Format a number for a cell: integers bare, others rounded to 6 dp, trailing
;; ".0" stripped.
(define (org--fmt-num n)
  (let* ((n2 (if (integer? n) n (/ (round (* n 1000000.0)) 1000000.0)))
         (s (number->string n2)))
    (if (ends-with? s ".0") (substring s 0 (- (string-length s) 2)) s)))

;; --- grid evaluation --------------------------------------------------------
(define (org--cell-num grid r c)
  (let* ((row (if (and (>= r 1) (<= r (length grid))) (nth grid (- r 1)) '()))
         (v (if (and (>= c 1) (<= c (length row))) (nth row (- c 1)) ""))
         (n (string->number (string-trim v))))
    (if n n 0)))
(define (org--subst-at grid expr)
  (let loop ((s expr) (acc ""))
    (let ((m (string-match "@([0-9]+)\\$([0-9]+)" s)))
      (if (< m 0) (string-append acc s)
          (let* ((c (regexp-captures "@([0-9]+)\\$([0-9]+)" s))
                 (whole (car c)) (r (string->number (nth c 1))) (col (string->number (nth c 2)))
                 (before (byte-take s m)) (after (byte-drop s (+ m (utf8-length whole)))))
            (loop after (string-append acc before "(" (org--fmt-num (org--cell-num grid r col)) ")")))))))
(define (org--subst-dollar grid curr expr)
  (let loop ((s expr) (acc ""))
    (let ((m (string-match "\\$([0-9]+)" s)))
      (if (< m 0) (string-append acc s)
          (let* ((c (regexp-captures "\\$([0-9]+)" s))
                 (whole (car c)) (col (string->number (nth c 1)))
                 (before (byte-take s m)) (after (byte-drop s (+ m (utf8-length whole)))))
            (loop after (string-append acc before "(" (org--fmt-num (org--cell-num grid curr col)) ")")))))))
;; Aggregate a list of numeric cell values for Calc vector functions.
(define (org--agg-values fn vals)
  (cond ((null? vals) 0)
        ((equal? fn "vsum") (apply + vals))
        ((equal? fn "vmean") (/ (* 1.0 (apply + vals)) (length vals)))
        ((equal? fn "vmin") (apply min vals))
        ((equal? fn "vmax") (apply max vals))
        (else 0)))
;; Collect numeric values across rectangular cell range [r1..r2] x [c1..c2].
(define (org--range-nums grid r1 c1 r2 c2)
  (let ((ra (min r1 r2)) (rb (max r1 r2))
        (ca (min c1 c2)) (cb (max c1 c2)))
    (let row-loop ((r ra) (acc '()))
      (if (> r rb) (reverse acc)
          (let col-loop ((c ca) (acc acc))
            (if (> c cb) (row-loop (+ r 1) acc)
                (col-loop (+ c 1) (cons (org--cell-num grid r c) acc))))))))
;; Resolve hline-relative `@I..@II` row bounds (1-based grid rows): between the
;; 1st and 2nd hlines when two exist, else from after the 1st hline through the
;; row immediately above `curr`.
(define (org--hline-bounds slice curr)
  (let loop ((ls slice) (rows 0) (h1 #f) (h2 #f))
    (cond ((null? ls)
           (let ((r1 (if h1 (+ h1 1) 1))
                 (r2 (if h2 h2 (- curr 1))))
             (cons r1 r2)))
          ((org--table-sep? (car ls))
           (cond ((not h1) (loop (cdr ls) rows rows #f))
                 ((not h2) (loop (cdr ls) rows h1 rows))
                 (else (loop (cdr ls) rows h1 h2))))
          (else (loop (cdr ls) (+ rows 1) h1 h2)))))
;; Substitute Calc vector aggregates `vsum(...)`, `vmean(...)`, `vmin(...)`,
;; `vmax(...)` over `@R1$C1..@R2$C2`, `$C1..$C2`, or `@I..@II` ranges.
(define (org--subst-ranges grid curr col slice expr)
  (let ((pat "(vsum|vmean|vmin|vmax)\\([ \t]*([^)]*)[ \t]*\\)"))
    (let loop ((s expr) (acc ""))
      (let ((m (string-match pat s)))
        (if (< m 0) (string-append acc s)
            (let* ((c (regexp-captures pat s))
                   (whole (car c)) (fn (nth c 1)) (arg (string-trim (nth c 2)))
                   (before (byte-take s m)) (after (byte-drop s (+ m (utf8-length whole))))
                   (rc (regexp-captures "^@([0-9]+)\\$([0-9]+)\\.\\.@([0-9]+)\\$([0-9]+)$" arg))
                   (cc (regexp-captures "^\\$([0-9]+)\\.\\.\\$([0-9]+)$" arg))
                   (hc (regexp-captures "^@I\\.\\.@II$" arg))
                   (vals (cond ((not (null? rc))
                                (org--range-nums grid
                                                 (string->number (nth rc 1))
                                                 (string->number (nth rc 2))
                                                 (string->number (nth rc 3))
                                                 (string->number (nth rc 4))))
                               ((not (null? cc))
                                (org--range-nums grid curr (string->number (nth cc 1))
                                                 curr (string->number (nth cc 2))))
                               ((and (not (null? hc)) col)
                                (let ((hb (org--hline-bounds slice curr)))
                                  (if (> (car hb) (cdr hb))
                                      '()
                                      (org--range-nums grid (car hb) col (cdr hb) col))))
                               (else #f))))
              (if vals
                  (loop after (string-append acc before "(" (org--fmt-num (org--agg-values fn vals)) ")"))
                  (loop after (string-append acc before whole)))))))))
(define (org--subst-refs expr grid curr . extra)
  (let* ((col (if (pair? extra) (car extra) #f))
         (slice (if (and (pair? extra) (pair? (cdr extra))) (cadr extra) '()))
         (e0 (org--subst-ranges grid curr col slice expr)))
    (org--subst-dollar grid curr (org--subst-at grid e0))))

(define (org--row-set cells col val)
  (let ((n (max col (length cells))))
    (let loop ((i 1) (acc '()))
      (if (> i n) (reverse acc) (loop (+ i 1) (cons (if (= i col) val (org--cell cells (- i 1))) acc))))))
(define (org--grid-set grid r col val)
  (let loop ((g grid) (i 1) (acc '()))
    (cond ((null? g) (reverse acc))
          ((= i r) (loop (cdr g) (+ i 1) (cons (org--row-set (car g) col val) acc)))
          (else (loop (cdr g) (+ i 1) (cons (car g) acc))))))

(define (org--apply-formula grid fstr) (org--apply-formula-from grid fstr 1))
;; Like org--apply-formula, but a column formula ($C=...) only fills rows
;; `first`.. — the rows above a table's first hline are its header, which Org
;; never overwrites. Field formulas (@R$C=...) still address any row.
(define (org--apply-formula-from grid fstr first . extra)
  (let ((slice (if (pair? extra) (car extra) '()))
        (c (regexp-captures "^[ \t]*(@?[0-9]*\\$[0-9]+)[ \t]*=[ \t]*(.*)$" fstr)))
    (if (null? c) grid
        (let* ((lhs (nth c 1)) (rhs (nth c 2)) (atc (regexp-captures "@([0-9]+)\\$([0-9]+)" lhs)))
          (if (not (null? atc))
              (let ((tr (string->number (nth atc 1)))
                    (tc (string->number (nth atc 2))))
                (org--grid-set grid tr tc
                               (org--fmt-num (org--eval-arith (org--subst-refs rhs grid tr tc slice)))))
              (let ((col (string->number (nth (regexp-captures "\\$([0-9]+)" lhs) 1))))
                (let loop ((r first) (g grid))
                  (if (> r (length grid)) g
                      (loop (+ r 1)
                            (org--grid-set g r col
                                           (org--fmt-num (org--eval-arith (org--subst-refs rhs g r col slice)))))))))))))

;; (slice-index . cells) for each non-separator row of a table slice.
(define (org--table-grid slice)
  (let loop ((ls slice) (i 0) (acc '()))
    (cond ((null? ls) (reverse acc))
          ((org--table-sep? (car ls)) (loop (cdr ls) (+ i 1) acc))
          (else (loop (cdr ls) (+ i 1) (cons (cons i (org--table-cells (car ls))) acc))))))
;; 1-based grid row of the first data row: the row after the header block when
;; the table has an hline below at least one row, else 1 (no header).
(define (org--table-first-data-row slice)
  (let loop ((ls slice) (rows 0))
    (cond ((null? ls) 1)
          ((org--table-sep? (car ls)) (if (> rows 0) (+ rows 1) (loop (cdr ls) rows)))
          (else (loop (cdr ls) (+ rows 1))))))
(define (org--grid->slice slice rows grid2)
  (let loop ((ls slice) (i 0) (rs rows) (gs grid2) (acc '()))
    (cond ((null? ls) (reverse acc))
          ((and (not (null? rs)) (= (car (car rs)) i))
           (loop (cdr ls) (+ i 1) (cdr rs) (cdr gs) (cons (org--row-from-cells (car gs)) acc)))
          (else (loop (cdr ls) (+ i 1) rs gs (cons (car ls) acc))))))

(define (org--tblfm-line? line)
  (>= (string-match "^[ \t]*#\\+TBLFM:" line) 0))
(define (org--tblfm-after end)
  (let ((lines (org--lines)) (n (org--total-lines)))
    (if (and (< (+ end 1) n) (org--tblfm-line? (nth lines (+ end 1)))) (+ end 1) #f)))
(define (org--tblfm-formulas line)
  (let ((c (regexp-captures "#\\+TBLFM:[ \t]*(.*)$" line)))
    (if (null? c) '() (filter (lambda (x) (not (equal? (string-trim x) ""))) (split-many (nth c 1) "::")))))

;; Recompute the table at point from its #+TBLFM: line (or just re-align it).
;; Also works when point is directly on the #+TBLFM: line below a table.
(define-command (org-table-recalculate)
  (let* ((L (buffer-line))
         (on-tblfm (org--tblfm-line? (org--line-text L)))
         (table-line (if (and on-tblfm (> L 0)) (- L 1) L))
         (b (org--table-bounds table-line)))
    (if (not b) (message "Not in a table")
        (let* ((start (nth b 0))
               (end (nth b 1))
               (fl (if on-tblfm L (org--tblfm-after end))))
          (if (not fl) (org-table-align)
              (let* ((slice (org--slice (org--lines) start end))
                     (rows (org--table-grid slice))
                     (grid (map cdr rows))
                     (formulas (org--tblfm-formulas (org--line-text fl)))
                     (first (org--table-first-data-row slice))
                     (grid2 (let loop ((fs formulas) (g grid))
                              (if (null? fs) g
                                  (loop (cdr fs) (org--apply-formula-from g (car fs) first slice))))))
                (org--replace-line-range start end (org--format-table (org--grid->slice slice rows grid2)))
                (message "Table recalculated")))))))


;; ===========================================================================
;; Layer 7l — babel noweb / named blocks / inline + list-item editing
;; ===========================================================================
;; Body of the src block named NAME (via a #+name: line), or #f.
(define (org--named-block-body name)
  (let ((pat (string-append "(?i)^[ \t]*#\\+name:[ \t]*" (regexp-quote name) "[ \t]*$")))
    (let loop ((ls (org--lines)))
      (cond ((null? ls) #f)
            ((>= (string-match pat (car ls)) 0)
             (let skip ((rest (cdr ls)))
               (cond ((null? rest) #f)
                     ((org--block-begin? (car rest))
                      (let end ((body (cdr rest)) (acc '()))
                        (cond ((null? body) (join-lines (reverse acc)))
                              ((org--block-end? (car body)) (join-lines (reverse acc)))
                              (else (end (cdr body) (cons (car body) acc))))))
                     ((equal? (string-trim (car rest)) "") (skip (cdr rest)))
                     (else #f))))
            (else (loop (cdr ls)))))))
;; Expand <<name>> noweb references in a block body.
(define (org--expand-noweb body)
  (let loop ((s body) (acc '()))
    (let ((m (string-match "<<([A-Za-z0-9_-]+)>>" s)))
      (if (< m 0)
          (apply string-append (reverse (cons s acc)))
          (let* ((c (regexp-captures "<<([A-Za-z0-9_-]+)>>" s))
                 (whole (car c)) (name (nth c 1))
                 (before (byte-take s m)) (after (byte-drop s (+ m (utf8-length whole)))))
            (loop after (cons (or (org--named-block-body name) "") (cons before acc))))))))

;; C-c C-c on an inline `src_lang{code}` runs it and appends {{{results(…)}}}.
(define-command (org-babel-execute-inline)
  (let* ((L (buffer-line)) (line (org--line-text L))
         (m (string-match "src_([A-Za-z0-9]+)(\\[[^]]*\\])?\\{([^}]*)\\}" line)))
    (if (< m 0) (message "No inline src at point")
        (let* ((c (regexp-captures "src_([A-Za-z0-9]+)(\\[[^]]*\\])?\\{([^}]*)\\}" line))
               (whole (car c))
               (res (org--run-src (nth c 1) (nth c 3)))
               (out (trim-end (if (string? res) res (join-lines (map car res)))))
               (pos (+ (org--line-start L) m (utf8-length whole)))
               ;; A previous run's result right after the call is replaced, not
               ;; stacked (Org rewrites its {{{results(…)}}} macro in place).
               (prev (regexp-captures "^[ \t]*\\{\\{\\{results\\(.*?\\)\\}\\}\\}"
                                      (byte-drop line (+ m (utf8-length whole)))))
               (old-end (+ pos (if (null? prev) 0 (utf8-length (car prev))))))
          (replace-region pos old-end (string-append " {{{results(" out ")}}}"))
          (message "Inline src executed")))))


;; ===========================================================================
;; Layer 5b — babel (execute source blocks)
;; ===========================================================================

(define (org--run-src lang body)
  (let ((cmd (cond ((or (equal? lang "sh") (equal? lang "bash") (equal? lang "shell")) (list "bash"))
                   ((or (equal? lang "python") (equal? lang "python3")) (list "python3"))
                   ((equal? lang "ruby") (list "ruby"))
                   ((or (equal? lang "js") (equal? lang "javascript") (equal? lang "node")) (list "node"))
                   (else #f))))
    (cond ((or (equal? lang "scheme") (equal? lang "steel")) (org--run-scheme body))
          ((not cmd) (string-append "Unsupported src language: " lang))
          (else
           (let* ((res (call-process-full (car cmd) (cdr cmd) (string-append body "\n")))
                  (out (trim-end (nth res 1))) (err (trim-end (nth res 2))))
             (if (equal? out "") err out))))))

;; --- scheme blocks ----------------------------------------------------------
;; A `scheme` block runs in the editor's own Steel engine, like an elisp block
;; in Emacs: its defines persist and it can call any editor function. The value
;; of the last form is the result. A string is written as-is; a chart (a plot
;; from plot.scm — rows of (text spans)) is written as its text and keeps its
;; colors; anything else is printed.
(define (org--styled-rows? v)
  (and (list? v) (not (null? v))
       (all? (lambda (r) (and (list? r) (= (length r) 2)
                              (string? (car r)) (list? (cadr r))))
             v)))

(define (org--run-scheme body)
  (with-handler
    (lambda (err)
      (string-append "Error: " (if (error-object? err) (error-object-message err) (to-string err))))
    (let ((v (eval-string (string-append "(begin\n" body "\n)"))))
      (cond ((string? v) v)
            ((void? v) "")
            ((org--styled-rows? v) v)
            (else (to-string v))))))



;; Existing #+RESULTS block right after `start` (skipping blanks): (s e) or #f.
(define (org--existing-results lines start n)
  (let skip ((i start))
    (cond ((>= i n) #f)
          ((equal? (string-trim (nth lines i)) "") (skip (+ i 1)))
          ((>= (string-match "^[ \t]*#\\+[rR][eE][sS][uU][lL][tT][sS]:" (nth lines i)) 0)
           (let body ((j (+ i 1)))
             (cond ((>= j n) (list i (- j 1)))
                   ((or (>= (string-match "^[ \t]*:" (nth lines j)) 0)
                        (>= (string-match "^[ \t]*\\|" (nth lines j)) 0))
                    (body (+ j 1)))
                   (else (list i (- j 1))))))
          (else #f))))

;; Write `out` as a #+RESULTS: block after line `el`, replacing the one
;; already there. `out` is a string or chart rows (see org--styled-rows?); each
;; result line is prefixed `: ` so Org keeps it verbatim.
(define (org--write-results el out)
  (let* ((lines (org--lines)) (n (length lines))
         (texts (if (string? out) (split-many out "\n") (map car out)))
         (res-lines (cons "#+RESULTS:" (map (lambda (l) (string-append ": " l)) texts)))
         (ex (org--existing-results lines (+ el 1) n))
         (rest-start (if ex (+ (nth ex 1) 1) (+ el 1)))
         (before (org--slice lines 0 el))
         (rest (org--slice lines rest-start (- n 1))))
    (unless (string? out) (org--remember-chart-rows out))
    ;; One blank line separates the results from what follows — but only
    ;; add it when `rest` doesn't already start with one, or every re-run
    ;; would stack another blank line (the old one survives in `rest`).
    (org--replace-all
     (join-lines (append before res-lines
                         (if (and (not (null? rest))
                                  (equal? (string-trim (car rest)) ""))
                             '()
                             (list ""))
                         rest)))))

;; C-c C-c inside a src block — run it, write a #+RESULTS block after it.
(define-command (org-babel-execute)
  (let ((L0 (buffer-line))
        (b (org--src-block-bounds (buffer-line))))
    (if (not b)
        (message "Not in a src block")
        (let* ((el (nth b 1)) (lang (nth b 2))
               (lines (org--lines))
               (body (org--expand-noweb (join-lines (org--slice lines (+ (nth b 0) 1) (- el 1))))))
          (org--write-results el (org--run-src lang body))
          (goto-line L0)
          (org--fontify-schedule)
          (message "Block executed")))))


;; ===========================================================================
;; Layer 6 — inline images + LaTeX preview
;; ===========================================================================
;; These display decoded bitmaps on rows reserved below their line, via the
;; `set-line-image` / `clear-line-images` primitives. The image and LaTeX
;; toggles share that one display layer, so turning one on clears the other.

;; --- inline images ----------------------------------------------------------
;; Absolute path of the local image a `[[file:…]]` / `[[…]]` link points at, or
;; #f. Like Org, only undescribed links to a recognised image type count.
;; Raster types the `image` crate decodes. (SVG is vector — not handled here, so
;; an .svg link stays a normal clickable link rather than silently blank.)
(define (org--image-path? p)
  (>= (string-match "(?i)\\.(png|jpe?g|gif|bmp|webp)$" p) 0))
(define (org--resolve-path p)
  (cond ((>= (string-match "^[/~]" p) 0) p)            ; absolute / home
        (else (path-join (buffer-directory) p))))
(define (org--image-link-path line)
  (let ((c (regexp-captures "\\[\\[(file:)?([^]]+)\\]\\]" line)))
    (if (and (not (null? c)) (org--image-path? (nth c 2)))
        (org--resolve-path (nth c 2))
        #f)))

;; Per-buffer "shown?" flags for the two displays (defined up front so either
;; show-fn can clear the other — they share the one line-image layer).
(define *org-images-shown* '())
(define *org-latex-shown* '())
(define (org--images-shown?) (if (buffer-state-get *org-images-shown* #f) #t #f))
(define (org--set-images-shown v)
  (set! *org-images-shown* (buffer-state-set *org-images-shown* v)))
(define (org--latex-shown?) (if (buffer-state-get *org-latex-shown* #f) #t #f))
(define (org--set-latex-shown v)
  (set! *org-latex-shown* (buffer-state-set *org-latex-shown* v)))

(define-command (org-display-inline-images)
  (clear-line-images)
  (org--set-latex-shown #f)
  (let loop ((lines (org--lines)) (i 0) (n 0))
    (if (null? lines)
        (begin (org--set-images-shown #t)
               (message (string-append "Displaying " (int->string n) " inline image(s)")))
        (let ((p (org--image-link-path (car lines))))
          (if p
              (begin (set-line-image i p) (loop (cdr lines) (+ i 1) (+ n 1)))
              (loop (cdr lines) (+ i 1) n))))))

(define-command (org-remove-inline-images)
  (clear-line-images) (org--set-images-shown #f) (message "Inline images hidden"))

;; C-c C-x C-v — toggle inline image display.
(define-command (org-toggle-inline-images)
  (if (org--images-shown?) (org-remove-inline-images) (org-display-inline-images)))

;; --- LaTeX preview ----------------------------------------------------------
;; Render `$…$` fragments to PNG with the system TeX toolchain (latex + dvipng)
;; and display them inline — the org-preview-latex model. Tunable from init.scm.
(define *org-latex-density* "150")               ; dvipng -D (dots per inch)
(define *org-latex-fg* "rgb 0.85 0.85 0.85")     ; light, for dark themes
(define (org--latex-tmpdir)
  (let ((t (getenv "TMPDIR"))) (path-join (if (equal? t "") "/tmp" t) "macros-org-latex")))

;; Inner math of the first `$…$` on a line, or #f.
(define (org--latex-fragment line)
  (let ((c (regexp-captures "\\$([^$\n]+)\\$" line))) (if (null? c) #f (nth c 1))))

;; Compile one fragment → png path (or #f). Writes a standalone doc, runs latex
;; then dvipng in a temp dir; both shell out via call-process(-full).
(define (org--latex->png inner idx)
  (let* ((dir (org--latex-tmpdir))
         (base (string-append "frag-" (int->string idx)))
         (tex (path-join dir (string-append base ".tex")))
         (dvi (path-join dir (string-append base ".dvi")))
         (png (path-join dir (string-append base ".png")))
         (doc (string-append
                "\\documentclass[preview,border=2pt]{standalone}\n"
                "\\usepackage{amsmath,amssymb,amsfonts}\n"
                "\\begin{document}\n\\( " inner " \\)\n\\end{document}\n")))
    ;; A previous run's output must not stand in for this one: when latex fails
    ;; on an edited fragment, the stale .dvi/.png would show the old formula.
    (delete-file dvi)
    (delete-file png)
    (write-file tex doc)
    (call-process-full "latex"
      (list "-interaction=nonstopmode" "-halt-on-error" "-output-directory" dir tex) "")
    (if (not (file-exists? dvi))
        #f
        (begin
          (call-process-full "dvipng"
            (list "-D" *org-latex-density* "-T" "tight" "-bg" "Transparent"
                  "-fg" *org-latex-fg* "-o" png dvi) "")
          (if (file-exists? png) png #f)))))

(define (org-show-latex-previews)
  (clear-line-images)
  (org--set-images-shown #f)
  (call-process "mkdir" (list "-p" (org--latex-tmpdir)))
  (let loop ((lines (org--lines)) (i 0) (idx 0) (n 0))
    (if (null? lines)
        (begin (org--set-latex-shown #t)
               (message (if (= n 0)
                            "No $…$ fragments (or latex/dvipng not found)"
                            (string-append "Rendered " (int->string n) " LaTeX fragment(s)"))))
        (let ((frag (org--latex-fragment (car lines))))
          (if frag
              (let ((png (org--latex->png frag idx)))
                (when png (set-line-image i png))
                (loop (cdr lines) (+ i 1) (+ idx 1) (if png (+ n 1) n)))
              (loop (cdr lines) (+ i 1) idx n))))))

(define (org-remove-latex-previews)
  (clear-line-images) (org--set-latex-shown #f) (message "LaTeX previews hidden"))

;; C-c C-x C-l — toggle LaTeX fragment previews.
(define-command (org-toggle-latex-preview)
  (if (org--latex-shown?) (org-remove-latex-previews) (org-show-latex-previews)))

