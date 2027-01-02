;; requires: core grid-keys
;; Grid Scheme commands, find & replace, workbook sheets, and formula functions.

;; --- Commands written in Scheme -----------------------------------------------

;; (grid-map-cells f) — replace every selected cell (skipping rows a filter
;; hides) with (f value), as one edit / one undo step. Reads synchronously,
;; so it needs a grid under grid-cell's size limit.
(define (grid-map-cells f)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let* ((sel (grid-selection))
             (dims (grid-dimensions))
             (r0 (list-ref sel 0))
             (c0 (list-ref sel 1))
             (r1 (min (list-ref sel 2) (- (car dims) 1)))
             (c1 (min (list-ref sel 3) (- (cadr dims) 1))))
        (define (row-cells r c acc)
          (if (< c c0)
              acc
              (row-cells r (- c 1) (cons (list r c (f (grid-cell r c))) acc))))
        (define (rows r acc)
          (cond ((< r r0) acc)
                ((grid-row-visible? r) (rows (- r 1) (row-cells r c1 acc)))
                (else (rows (- r 1) acc))))
        (grid-set-cells (rows r1 '())))))

;; Strip leading/trailing whitespace from the selected cells.
(define-command (grid-trim-cells)
  (grid-map-cells string-trim))

;; `C-c C-v` / `zP`: Excel's Paste Special — pick what the newest kill pastes.
(define grid-paste-special--choices
  (list (list "values" grid-paste-values)
        (list "formulas" grid-paste)
        (list "formats" grid-paste-formats)
        (list "transpose" grid-paste-transpose)))
(define (grid-paste-special--pick choice)
  (let ((hit (assoc choice grid-paste-special--choices)))
    (if hit
        ((cadr hit))
        (message (string-append "No paste called " choice)))))
(define-command (grid-paste-special)
  (completing-read "Paste special: " (map car grid-paste-special--choices)
                   'grid-paste-special--pick))

;; `C-c C-d` / `du` (helix `gx`): Remove duplicates (Excel's Data › Remove
;; Duplicates). Prompts for the columns to compare — header names (or
;; letters), comma-separated; empty means the selection's columns, or all.
;; From Scheme, pass them: (grid-remove-duplicates '("email" "name")).
(define (grid-column-letter i)
  (let ((ch (string (integer->char (+ 65 (remainder i 26))))))
    (if (< i 26) ch (string-append (grid-column-letter (- (quotient i 26) 1)) ch))))
(define (grid-remove-duplicates--choices)
  (let ((names (filter (lambda (n) (not (equal? (string-trim n) "")))
                       (grid-header-names))))
    (if (null? names)
        (map grid-column-letter (range 0 (min 702 (cadr (grid-dimensions)))))
        names)))
(define (grid-remove-duplicates . cols)
  (if (null? cols)
      (completing-read "Remove duplicates comparing columns (a, b; empty: all): "
                       (grid-remove-duplicates--choices)
                       'grid-remove-duplicates-impl)
      (grid-remove-duplicates-impl (car cols))))
(register-command 'grid-remove-duplicates)

;; --- Find & replace --------------------------------------------------------------
;; `M-%` grid-query-replace / `C-M-%` grid-query-replace-regexp (`g %` / `g &`
;; under evil/helix) ask at each cell; grid-replace / grid-replace-regexp
;; replace without asking; evil's `:s/old/new/[gci]` works on the selection
;; and `:%s` on the whole sheet. They all act on the selection, or the whole
;; sheet when only the cursor cell is "selected", and skip rows a filter
;; hides. A formula cell matches by its formula text (`=SUM(A1:A9)`), like
;; Excel's Replace (Look in: Formulas): replacing there rewrites the formula.
;; Case and the replacement syntax follow Emacs's query-replace (`\1` `\&` in
;; a regexp's replacement; a FROM without capitals matches any case and
;; copies it); `:s` uses Vim's (`\1` `&`, the `i` / `I` / `\c` case flags).
;; The unit is a cell: `y` replaces every match in it (`:s` without `g`, just
;; its first). Each command — a whole query session included — is ONE undo
;; step.
;;
;; Session keys: y / SPC replace, n / DEL skip, ! replace the rest, . replace
;; this one and stop, q / RET (or any other key) stop, ? help.

;; (grid-replace--range scope) → (r0 c0 r1 c1): 'selection is the selection
;; as it is, 'sheet every cell, 'auto the selection unless it's one cell.
(define (grid-replace--range scope)
  (let* ((sel (grid-selection))
         (dims (grid-dimensions))
         (whole (list 0 0 (max 0 (- (car dims) 1)) (max 0 (- (cadr dims) 1))))
         (one? (and (= (list-ref sel 0) (list-ref sel 2))
                    (= (list-ref sel 1) (list-ref sel 3)))))
    (cond ((equal? scope 'sheet) whole)
          ((equal? scope 'selection) sel)
          (one? whole)
          (else sel))))

(define (grid-replace--plural n)
  (string-append (int->string n) " cell" (if (= n 1) "" "s")))

;; (grid-replace-all from to mode scope) — replace without asking, one undo
;; step; returns how many cells changed. mode: 'literal or 'regexp (or 'raw /
;; 'raw-first: a regex-crate pattern and `${1}` replacement, what `:s`
;; translates to); scope as for grid-replace--range.
(define (grid-replace-all from to mode scope)
  (grid-replace--in-range from to mode (grid-replace--range scope)))

(define (grid-replace--in-range from to mode range)
  (if (buffer-read-only?)
      (begin (message "Buffer is read-only") 0)
      (let ((hits (grid-replace-matches from to mode range)))
        (cond ((string? hits) (message hits) 0)
              (else
               (when (not (null? hits))
                 (grid-set-cells (map (lambda (h) (list (car h) (cadr h) (list-ref h 3))) hits)))
               (message (string-append "Replaced " (grid-replace--plural (length hits))))
               (length hits))))))

;; The query session.
(define *grid-qr-hits* (list->vector '()))   ; ((row col old new) …)
(define *grid-qr-n* 0)
(define *grid-qr-idx* 0)
(define *grid-qr-count* 0)
(define *grid-qr-label* "")
(define *grid-qr-active?* #f)

(define (grid-qr-hit i) (vector-ref *grid-qr-hits* i))

;; Start asking about each changed cell of `range`; `label` heads the prompt.
(define (grid-qr-start from to mode range label)
  (if (buffer-read-only?)
      (message "Buffer is read-only")
      (let ((hits (grid-replace-matches from to mode range)))
        (cond ((string? hits) (message hits))
              ((null? hits) (message (string-append "No matches for \"" from "\"")))
              (else
               (set! *grid-qr-hits* (list->vector hits))
               (set! *grid-qr-n* (length hits))
               (set! *grid-qr-idx* 0)
               (set! *grid-qr-count* 0)
               (set! *grid-qr-label* label)
               (set! *grid-qr-active?* #t)
               (undo-amalgamate-begin)
               (grid-qr-show ""))))))

(define (grid-qr-clip s)
  (if (> (string-length s) 40) (string-append (substring s 0 40) "…") s))

;; Put the cursor on the current cell and wait for a key.
(define (grid-qr-show note)
  (if (>= *grid-qr-idx* *grid-qr-n*)
      (grid-qr-finish)
      (let ((h (grid-qr-hit *grid-qr-idx*)))
        (grid-move-to (car h) (cadr h))
        (read-key-start
         (string-append note (if (equal? note "") "" "  ") *grid-qr-label*
                        " (" (int->string (+ *grid-qr-idx* 1)) "/" (int->string *grid-qr-n*)
                        "): " (grid-qr-clip (list-ref h 2)) " → " (grid-qr-clip (list-ref h 3))
                        "  (y/n/!/q, ? help)")
         'grid-qr-key))))

(define (grid-qr-replace! i)
  (let ((h (grid-qr-hit i)))
    (grid-set-cell (car h) (cadr h) (list-ref h 3))
    (set! *grid-qr-count* (+ *grid-qr-count* 1))))

;; `!`: every remaining cell in one write.
(define (grid-qr-replace-rest!)
  (let loop ((i (- *grid-qr-n* 1)) (acc '()))
    (if (< i *grid-qr-idx*)
        (when (not (null? acc))
          (grid-set-cells acc)
          (set! *grid-qr-count* (+ *grid-qr-count* (length acc))))
        (let ((h (grid-qr-hit i)))
          (loop (- i 1) (cons (list (car h) (cadr h) (list-ref h 3)) acc))))))

(define (grid-qr-advance)
  (set! *grid-qr-idx* (+ *grid-qr-idx* 1))
  (grid-qr-show ""))

(define (grid-qr-key k)
  (cond
    ((not *grid-qr-active?*) (read-key-stop))
    ((or (equal? k "y") (equal? k " ")) (grid-qr-replace! *grid-qr-idx*) (grid-qr-advance))
    ((member k (list "n" "backspace" "delete")) (grid-qr-advance))
    ((equal? k "!") (grid-qr-replace-rest!) (grid-qr-finish))
    ((equal? k ".") (grid-qr-replace! *grid-qr-idx*) (grid-qr-finish))
    ((member k (list "?" "h" "f1"))
     (grid-qr-show "y/SPC replace, n/DEL skip, ! all the rest, . this one and stop, q/RET stop."))
    ;; q, RET, Escape, C-g — and like Emacs, any other key — end the session.
    (else (grid-qr-finish))))

;; End the session: release the key capture and close the undo group.
(define (grid-qr-finish)
  (read-key-stop)
  (set! *grid-qr-active?* #f)
  (undo-amalgamate-end)
  (message (string-append "Replaced " (grid-replace--plural *grid-qr-count*))))

;; Prompting: the range is taken before the minibuffer opens; an empty FROM
;; reuses the previous pair, as in Emacs.
(define *grid-qr-defaults* #f)   ; (from . to)
(define *grid-qr-kind* 'query)
(define *grid-qr-range* '(0 0 0 0))
(define *grid-qr-from* "")

(define (grid-qr-kind-label kind)
  (cond ((equal? kind 'query) "Query replace")
        ((equal? kind 'query-regexp) "Query replace regexp")
        ((equal? kind 'string) "Replace string")
        (else "Replace regexp")))

(define (grid-qr-read kind)
  (set! *grid-qr-kind* kind)
  (set! *grid-qr-range* (grid-replace--range 'auto))
  (read-string (string-append (grid-qr-kind-label kind)
                              (if *grid-qr-defaults*
                                  (string-append " (default " (car *grid-qr-defaults*)
                                                 " -> " (cdr *grid-qr-defaults*) ")")
                                  "")
                              ": ")
               'grid-qr-read-from))

(define (grid-qr-read-from s)
  (cond ((and (equal? s "") *grid-qr-defaults*)
         (grid-qr-run (car *grid-qr-defaults*) (cdr *grid-qr-defaults*)))
        ((equal? s "") (message "Nothing to replace"))
        (else (set! *grid-qr-from* s)
              (read-string (string-append (grid-qr-kind-label *grid-qr-kind*) " " s " with: ")
                           'grid-qr-read-to))))

(define (grid-qr-read-to s)
  (set! *grid-qr-defaults* (cons *grid-qr-from* s))
  (grid-qr-run *grid-qr-from* s))

(define (grid-qr-run from to)
  (let* ((kind *grid-qr-kind*)
         (mode (if (member kind '(query-regexp regexp)) 'regexp 'literal)))
    (if (member kind '(query query-regexp))
        (grid-qr-start from to mode *grid-qr-range*
                       (string-append (if (equal? mode 'regexp) "Query replacing regexp " "Query replacing ")
                                      from " with " to))
        (grid-replace--in-range from to mode *grid-qr-range*))))

(define-command (grid-query-replace) (grid-qr-read 'query))
(define-command (grid-query-replace-regexp) (grid-qr-read 'query-regexp))
(define-command (grid-replace) (grid-qr-read 'string))
(define-command (grid-replace-regexp) (grid-qr-read 'regexp))

;; The grid's `:s` (see Editor::grid_ex_substitute): pattern and replacement
;; already in regex-crate syntax; scope 'selection or 'sheet; `confirm?` is
;; the `c` flag.
(define (grid-substitute pat rep mode scope confirm?)
  (if confirm?
      (grid-qr-start pat rep mode (grid-replace--range scope)
                     (string-append "Substitute " pat " with " rep))
      (grid-replace-all pat rep mode scope)))

;; `C-c ^` / `gs` (and `C-u` before a sort key): org-table's sort prompt —
;; one key picks how the cursor's column compares; a capital sorts descending.
(define (grid-sort-prompt--key k)
  (define kinds '(("a" alpha #f) ("A" alpha #t) ("n" numeric #f) ("N" numeric #t)
                  ("t" time #f) ("T" time #t)))
  (let ((hit (assoc k kinds)))
    (if hit
        (grid-sort-as (cadr (grid-cursor)) (list-ref hit 2) (list-ref hit 1))
        (message "Sort cancelled"))))
(define-command (grid-sort-prompt)
  (read-char "Sort column by: [a]lpha [n]umeric [t]ime (capital: descending) "
             'grid-sort-prompt--key))

;; --- Workbook sheets (.xlsx tabs) ----------------------------------------------
;; (grid-sheets) lists a workbook's sheet names, (grid-current-sheet) names the
;; one shown, and (grid-open-sheet "Costs") shows another: the first sheet is
;; the file's own buffer, each other one opens as a buffer of its own,
;; "report.xlsx<Costs>" (reused while it's open). Saving from any of them
;; saves every sheet.
;;
;; Adding, renaming, deleting and moving sheets is one undo step each, taken
;; in the buffer shown after it (deleting the sheet shown: in the sheet shown
;; next). A CSV grid can grow a second sheet; it then saves as .xlsx.
;;
;; `C-c t` / `g t`: pick a sheet with Helm; the one shown is marked "current".
;; M-a there renames, deletes or moves the picked sheet.
(define (helm-grid-sheets--candidate s)
  (if (equal? s (grid-current-sheet)) (list s "current") s))
(define-command (helm-grid-sheets)
  (let ((sheets (grid-sheets)))
    (if (null? sheets)
        (message "One sheet here (C-c T a / g T a adds another)")
        (helm (list (list "Sheets" (map helm-grid-sheets--candidate sheets)
                          (list (list "Open sheet" 'grid-open-sheet)
                                (list "Rename sheet…" 'grid-rename-sheet--prompt)
                                (list "Delete sheet…" 'grid-delete-sheet--confirm)
                                (list "Add a sheet…" 'grid-add-sheet--from-helm))))))))

;; The name a new sheet is offered: Sheet2, Sheet3, … whichever is free.
(define (grid-next-sheet-name)
  (let ((taken (map string-downcase (grid-sheets))))
    (define (try n)
      (let ((name (string-append "Sheet" (number->string n))))
        (if (member (string-downcase name) taken) (try (+ n 1)) name)))
    (try (max 2 (+ (length taken) 1)))))

;; `C-c T a` / `g T a`: add an empty sheet after the last and show it; the
;; prompt offers the next free SheetN (RET takes it).
(define-command (grid-add-sheet . args)
  (if (null? args)
      (let ((suggested (grid-next-sheet-name)))
        (read-string "Add sheet: "
                     (lambda (name)
                       (grid-add-sheet-impl
                         (if (equal? (string-trim name) "") suggested name)))
                     suggested))
      (grid-add-sheet-impl (car args))))
(define (grid-add-sheet--from-helm sheet) (grid-add-sheet))

;; `C-c T r` / `g T r`: rename the sheet shown; every formula referring to it
;; (in any sheet) follows, and so does its buffer's name.
(define-command (grid-rename-sheet . args)
  (cond ((null? args) (grid-rename-sheet--prompt (grid-current-sheet)))
        ((null? (cdr args)) (grid-rename-sheet-impl "" (car args)))
        (else (grid-rename-sheet-impl (car args) (cadr args)))))
(define (grid-rename-sheet--prompt from)
  (if (equal? from "")
      (grid-rename-sheet-impl "" "")
      (read-string (string-append "Rename sheet " from " to: ")
                   (lambda (to)
                     (when (not (equal? (string-trim to) ""))
                       (grid-rename-sheet-impl from to)))
                   from)))

;; `C-c T d` / `g T d`: delete the sheet shown, after asking; formulas
;; referring to it show #REF!. The last sheet can't be deleted.
(define-command (grid-delete-sheet . args)
  (if (null? args)
      (grid-delete-sheet--confirm (grid-current-sheet))
      (grid-delete-sheet-impl (car args))))
(define (grid-delete-sheet--confirm name)
  (if (< (length (grid-sheets)) 2)
      (grid-delete-sheet-impl name)
      (y-or-n-p (string-append "Delete sheet " name "? (references to it become #REF!) ")
                (callback->name
                  (lambda (answer)
                    (when (equal? answer "yes") (grid-delete-sheet-impl name)))))))

;; `C-c T b`/`C-c T f` (`g T h`/`g T l`): move the sheet shown left or right.
(define-command (grid-move-sheet . args)
  (grid-move-sheet-impl (if (null? args) 1 (car args))))
(define-command (grid-move-sheet-left) (grid-move-sheet-impl -1))
(define-command (grid-move-sheet-right) (grid-move-sheet-impl 1))

;; `?` / `C-c ?`: every grid command in one menu (magit-style).
(define-command (grid-dispatch)
  (transient "Grid"
    (list
      (list "Move"
            (list "g" "Go to cell…" 'grid-goto)
            (list "j" "Jump to column…" 'grid-jump-to-column)
            (list "s" "Search…" 'grid-search-forward)
            (list "r" "Search backward…" 'grid-search-backward)
            (list "%" "Query replace…" 'grid-query-replace)
            (list "&" "Query replace regexp…" 'grid-query-replace-regexp)
            (list "R" "Replace all…" 'grid-replace)
            (list "l" "Recenter" 'grid-recenter))
      (list "Edit"
            (list "e" "Edit cell in a buffer" 'grid-edit-popup)
            (list "c" "Complete cell…" 'grid-complete-cell)
            (list "d" "Copy down / fill series" 'grid-copy-down)
            (list "y" "Paste values" 'grid-paste-values)
            (list "Y" "Paste special…" 'grid-paste-special)
            (list "V" "Formulas to values" 'grid-formulas-to-values)
            (list "|" "Fill down from first row" 'grid-fill-down)
            (list "_" "Fill right from first column" 'grid-fill-right)
            (list "E" "Fill selection with this cell" 'grid-fill-selection)
            (list "U" "Upcase" 'grid-upcase)
            (list "L" "Downcase" 'grid-downcase)
            (list "C" "Capitalize" 'grid-capitalize)
            (list "W" "Trim whitespace" 'grid-trim-cells))
      (list "Rows & columns"
            (list "o" "Insert row below" 'grid-insert-row-below)
            (list "O" "Insert row above" 'grid-insert-row-above)
            (list "i" "Insert column right" 'grid-insert-column-right)
            (list "k" "Delete row" 'grid-delete-row)
            (list "K" "Delete column" 'grid-delete-column)
            (list "D" "Remove duplicates…" 'grid-remove-duplicates)
            (list "p" "Move row up" 'grid-move-row-up)
            (list "n" "Move row down" 'grid-move-row-down)
            (list "b" "Move column left" 'grid-move-column-left)
            (list "f" "Move column right" 'grid-move-column-right)
            (list "h" "Hide column" 'grid-hide-column)
            (list "H" "Show hidden columns" 'grid-show-columns))
      (list "Sort & filter"
            (list "S" "Sort…" 'grid-sort-prompt)
            (list "/" "Filter…" 'grid-filter)
            (list "=" "Filter by this value" 'grid-filter-by-value)
            (list "N" "Narrow to selection" 'grid-narrow-to-selection)
            (list "w" "Widen" 'grid-widen))
      (list "View"
            (list "t" "Header row on/off" 'grid-toggle-header)
            (list "z" "Freeze rows on/off" 'grid-toggle-freeze)
            (list "Z" "Freeze panes on/off" 'grid-freeze-panes)
            (list "1" "Freeze first column on/off" 'grid-freeze-first-column)
            (list "a" "Auto-fit column" 'grid-autofit-column)
            (list "B" "Formula bar on/off" 'grid-formula-bar)
            (list "v" "Raw text view" 'grid-toggle-view))
      (list "Format"
            (list "*" "Bold on/off" 'grid-toggle-bold)
            (list "T" "Next text color" 'grid-cycle-text-color)
            (list "F" "Next fill color" 'grid-cycle-fill-color)
            (list "R" "Wrap text on/off" 'grid-toggle-wrap)
            (list "#" "Number format…" 'grid-number-format)
            (list "+" "More decimals" 'grid-increase-decimals)
            (list "-" "Fewer decimals" 'grid-decrease-decimals)
            (list "x" "Clear formatting" 'grid-clear-format))
      (list "Sheets"
            (list "G" "Go to sheet…" 'helm-grid-sheets)
            (list "A" "Add sheet…" 'grid-add-sheet)
            (list "R" "Rename sheet…" 'grid-rename-sheet)
            (list "D" "Delete sheet…" 'grid-delete-sheet)
            (list "<" "Move sheet left" 'grid-move-sheet-left)
            (list ">" "Move sheet right" 'grid-move-sheet-right))
      (list "Copy as"
            (list "X" "Org table" 'grid-copy-as-org)
            (list "M" "Markdown table" 'grid-copy-as-markdown)
            (list "J" "JSON" 'grid-copy-as-json)))))

;; --- Formulas: Scheme functions ------------------------------------------------
;; Make a Scheme function callable from grid formulas:
;;
;;   (define-grid-function (MARGIN price cost)
;;     (/ (- price cost) price))
;;
;; and `=MARGIN(E2, F2)` works in every grid (names are case-insensitive in
;; formulas). Arguments arrive as numbers, strings, #t/#f, "" for an empty
;; cell, an error as its text ("#N/A"), and a range as a list of rows (each a
;; list of values). Return one value; a list is #VALUE!.
;;
;; Grid functions run in their own interpreter (so a slow one never freezes
;; the editor, and one running past `grid-function-timeout` — 120 s unless
;; set — is stopped). That interpreter knows only what's shared with it: a
;; function sees its arguments and nothing else, and helpers it calls must be
;; defined with `define-grid-helper`:
;;
;;   (define-grid-helper (money x) (string-append "$" (number->string x)))
;;
;; Both forms also define the procedure here, so you can try it with M-:.
;; While a call runs its cell shows #CALC!; results are cached per arguments.
(define-syntax define-grid-function
  (syntax-rules ()
    ((_ (name arg ...) body ...)
     (begin
       (define (name arg ...) body ...)
       (grid-register-function "function" (symbol->string 'name)
                               '(define (name arg ...) body ...))))))

(define-syntax define-grid-helper
  (syntax-rules ()
    ((_ (name arg ...) body ...)
     (begin
       (define (name arg ...) body ...)
       (grid-register-function "helper" (symbol->string 'name)
                               '(define (name arg ...) body ...))))))
