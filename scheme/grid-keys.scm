;; requires: core

;; grid.scm — key bindings for grid buffers: CSV/TSV files shown as a
;; spreadsheet. The grid itself (storage, rendering, cell editing) is Rust;
;; every *binding* lives here, so all of it is overridable with `define-key`.
;;
;; A grid has two states, decided in Rust:
;;   grid normal — keys are commands, resolved against the keymaps below;
;;   cell insert — keys edit the text of one cell (Esc/Enter/Tab commit,
;;                 C-g cancels; with a range selected, C-RET writes the entry
;;                 into every selected cell, like grid-fill-selection); that
;;                 small editor is native and not rebindable.
;;
;; Keymaps follow the special-buffer convention (see evil.scm's
;; evil-collection section):
;;   "grid-mode"              — the Emacs-style bindings, always consulted;
;;   "evil-normal:grid-mode"  — consulted FIRST under evil-mode;
;;   "helix-normal:grid-mode" — consulted FIRST under helix-mode.
;; Under Emacs bindings a printable key that isn't bound starts editing the
;; cell with that character (spreadsheet behaviour); under evil/helix it's
;; swallowed. Ctrl/Alt chords nobody here binds fall through to the global
;; maps, so C-x C-s, M-x, and friends work as usual.
;;
;; --- Scripting the grid ------------------------------------------------------
;; Rows are 0-based; a column is a 0-based index or a name ("C" or 'C). All
;; of these act on the current buffer when it's a grid.
;;
;; Reads (instant, from the published snapshot):
;;   (grid-buffer?) (grid-cursor) → (row col)   (grid-selection) → (r0 c0 r1 c1)
;;   (grid-dimensions) → (rows cols)   (grid-current-value)   (grid-header?)
;;   (grid-header-names)   (grid-column-type col) → "int"/"float"/"bool"/"date"/"text"
;;   (grid-frozen-rows)   (grid-frozen-columns)   (grid-zoom) → percent
;;   (grid-editing?)
;;   (grid-sheets) → a workbook's sheet names   (grid-current-sheet) → the one shown
;;   (grid-cell row col)   (grid-row-values row)   (grid-column-values col)
;;     — any cell, synchronously, for grids up to a million cells (a copy
;;     made after each edit); a bigger grid raises an error: use
;;   (grid-read-range "A1:C50" 'fn) → calls (fn rows), rows a list of lists
;;     of strings (bulk data comes back by callback; ≤ 200,000 cells)
;;   (grid-filtered?)   (grid-row-visible? row)   (grid-visible-row-count)
;;
;; Edits — everything one command does is ONE undo step:
;;   (grid-set-cell row col "text")   (grid-set-cells (list (list row col "text") …))
;;   (grid-insert-rows at n) (grid-delete-rows at n)
;;   (grid-insert-columns at n) (grid-delete-columns at n)
;;   (grid-sort col descending?)          ; skips the header row
;;   (grid-sort-as col descending? 'numeric)   ; or 'alpha 'time 'auto
;;   (grid-map-cells f)  — each selected (visible) cell becomes (f value)
;;   (grid-fill-down) (grid-fill-right)  — Excel's Ctrl+D / Ctrl+R: copy the
;;     selection's first row (column) into the rest of it, formatting too;
;;     formulas move their relative references ($A$1 stays). With one row
;;     (column) or no selection, copy from the cell above (to the left).
;;   (grid-fill-selection)  — Excel's Ctrl+Enter: the cursor cell (or the
;;     entry being typed) into every selected cell, formulas adjusted.
;;   All of them skip rows a filter hides and hidden columns.
;;   (grid-remove-duplicates '("email"))  — delete rows repeating an earlier
;;     row on these columns (header names, letters or indices; '() for the
;;     selection's columns, or all), keeping the first. Looks at the
;;     selection's rows when it spans several, else the sheet's; never the
;;     header, nor rows a filter hides. Text ignores case, numbers compare by
;;     value (1 = 1.0), whitespace counts, formulas by their result.
;;   (grid-replace-all "old" "new" 'literal 'auto) → cells changed; 'regexp
;;     for a regexp (`\1` `\&` in "new"); scope 'auto (the selection, or the
;;     sheet when it's one cell), 'selection or 'sheet. Filtered-out rows are
;;     skipped and a formula matches by its text. (See "Find & replace".)
;;   (grid-replace-matches "old" "new" 'literal '(r0 c0 r1 c1)) → the cells
;;     that would change, ((row col old new) …), or an error message string
;;
;; Copy and Paste Special — a grid copy puts values on the clipboard for
;; other apps, and remembers its formulas and formatting for a paste back:
;;   (grid-paste)            formulas, references moved by the offset
;;   (grid-paste-values)     the copied results as plain values (numbers
;;     exact, errors as their error value, `=…` text stays text)
;;   (grid-paste-formats)    only the copied cells' formatting
;;   (grid-paste-transpose)  rows become columns
;;   (grid-paste-special)    pick one of these
;;   (grid-formulas-to-values)  the selected formulas become their results
;;   Each pastes the newest kill as one undo step; M-y swaps in an older
;;   kill, pasted the same way.
;;
;; View:
;;   (grid-move-to row col)   (grid-select-range r0 c0 r1 c1)
;;   (grid-set-column-width col px) (grid-set-row-height row px)   ; 100% px
;;   (grid-freeze-rows n)   (grid-freeze-columns n)   ; 0 unfreezes
;;   (grid-set-header #t)   (grid-set-zoom 125)
;;   (grid-set-column-hidden col #t)
;;   (grid-open-sheet "Costs")  — show another sheet (see "Workbook sheets")
;;
;; Workbook sheets — each one undo step (see "Workbook sheets" below):
;;   (grid-add-sheet "Costs")  — add an empty sheet (no argument: prompt)
;;   (grid-rename-sheet "Q1 Sales")  (grid-rename-sheet "Costs" "Q1 Sales")
;;     — rename the sheet shown (or Costs), rewriting every reference to it
;;   (grid-delete-sheet "Costs")  — delete without asking; references to it
;;     become #REF! (no argument: confirm, then delete the sheet shown)
;;   (grid-move-sheet -1)  — move the sheet shown one place left
;;   (grid-filter-rows col op value)  — show only rows whose col passes; the
;;     ops are the highlight-rule ones; filters stack; (grid-widen) clears
;;   (grid-column-choices col '("open" "closed"))  — what grid-complete-cell
;;     offers for col (default: the values already in the column)
;;
;; Styling — display only, never changes the file:
;;   (grid-column-face col 'keyword)                 ; a theme face
;;   (grid-format-column col "#,##0.00")             ; also "0.0%", "$#,##0", "0.000 kg"
;;   (grid-highlight-rule col ">" 1000 'error)       ; col #f = every column;
;;     ops: > >= < <= = != contains matches (regex) empty not-empty
;;     between ("10..20") duplicate top bottom (top/bottom take a count).
;;     The last matching rule wins; a face's background tints the cell.
;;   (grid-row-highlight-rule "D" "=" "late" 'error) ; color the whole row
;;   (grid-set-cell-face row col 'warning)  (grid-clear-cell-faces)
;;     A cell's own face beats rules, which beat row rules and column faces.
;;   (grid-stripe-rows #t)       ; zebra rows (the grid-stripe face), or a face
;;   (grid-header-face 'keyword) (grid-column-align col 'center)  ; left right auto
;;   (grid-clear-styles)
;;
;; Formatting by hand — what the M-o keys (`f` under evil/helix) do; it
;; moves with its cells and is undoable. CSV can't hold it, so saving a
;; formatted CSV grid saves it as .xlsx, which keeps it:
;;   (grid-set-cell-bold row col #t)
;;   (grid-set-cell-wrap row col #t)   ; Wrap Text: wrap within the column,
;;     showing every line (M-RET makes one); the row grows to fit unless its
;;     height was set by hand. An unwrapped cell shows its first line and ↵.
;;   (grid-set-cell-text-color row col 'red)   ; #f or 'none removes it
;;   (grid-set-cell-fill-color row col 'yellow)
;;     colors: red orange yellow green blue purple — a theme face named
;;     grid-<color> overrides one (its background is the fill)
;;   (grid-set-cell-number-format row col 'currency)
;;     presets: general number currency percent date text — or any Excel
;;     format code, e.g. "#,##0.0", "d mmm yyyy", "0.0%". Display only: the
;;     stored value is untouched. 'general removes it.
;;   (grid-set-number-format 'percent)   ; the selection (or cursor cell)
;;   (grid-clear-cell-formats)   ; bold, colors, number formats and wrap
;;
;; Settings (editor-wide):
;;   (grid-default-column-width 80)   (grid-max-autofit-width 400)
;;   (grid-auto-header 'detect)       ; or #t / #f to force row 1's role
;;   (grid-truncate-indicator "…")    ; shown at the end of cut-off text
;;
;; Hooks (add with `add-hook`):
;;   grid-load-hook          (fn buffer-name)  after a grid opens — set widths,
;;                           formats, rules, or freezing per file here.
;;   grid-cell-changed-hook  (fn changes), changes = ((row col old new) …), after
;;                           the user edits cells (not after Scheme's own writes,
;;                           so a hook that writes cells can't loop).
;;   grid-selection-changed-hook  (fn) after the cursor or selection moves;
;;                           read (grid-cursor) / (grid-selection) in it.
;;   grid-mode-hook          (fn) once per grid buffer, like any mode hook.
;;
;; Example: in init.scm, highlight big orders in any sales CSV.
;;   (define (my-sales-grid name)
;;     (when (string-contains? name "sales")
;;       (grid-format-column "E" "$#,##0.00")
;;       (grid-highlight-rule "D" ">" 400 'warning)))
;;   (add-hook "grid-load-hook" "my-sales-grid")

;; File extensions that open as a grid instead of text.
(grid-extensions '("csv" "tsv" "tab" "psv" "xlsx"))

;; --- Emacs-style (always active) ---------------------------------------------
;; Formatting by hand, on the selection or the cursor cell, under `prefix`
;; (M-o, and also `f` under evil/helix). It follows its cells through sorts
;; and row/column edits and undoes like any edit; a formatted CSV saves as
;; .xlsx. The color keys step through red → orange → yellow → green → blue →
;; purple → none. The number-format keys are Excel's Ctrl+Shift ones:
;; ~ general, ! number, $ currency, % percent, # date, @ text; `.`/`,` add or
;; drop a decimal place, `n` prompts for a preset or format code. `w` turns
;; Wrap Text on or off: the text wraps within the column and the row grows to
;; fit (unless its height was set by hand). `.` repeats.
(define (grid-bind-format km prefix)
  (define-keys km
    (map (lambda (b) (list (string-append prefix " " (car b)) (cadr b)))
         '(("b" grid-toggle-bold)
           ("c" grid-cycle-text-color)
           ("f" grid-cycle-fill-color)
           ("w" grid-toggle-wrap)
           ("d" grid-clear-format)
           ("n" grid-number-format)
           ("~" grid-format-general)
           ("!" grid-format-number)
           ("$" grid-format-currency)
           ("%" grid-format-percent)
           ("#" grid-format-date)
           ("@" grid-format-text)
           ("." grid-increase-decimals)
           ("," grid-decrease-decimals)))))

;; `M-o n` / `f n`: pick a number format for the selection — a preset, or
;; type any Excel format code ("#,##0.0", "d mmm yyyy").
(define-command (grid-number-format)
  (completing-read "Number format (preset or code): "
                   '("general" "number" "currency" "percent" "date" "text")
                   'grid-set-number-format))

(define (grid-bind-common km)
  (define-keys km
    '(("ctrl-f" grid-right)
      ("ctrl-b" grid-left)
      ("ctrl-n" grid-down)
      ("ctrl-p" grid-up)
      ("alt-f" grid-edge-right)
      ("alt-b" grid-edge-left)
      ("alt-n" grid-edge-down)
      ("alt-p" grid-edge-up)
      ("ctrl-a" grid-row-start)
      ("ctrl-e" grid-row-end)
      ("alt-<" grid-goto-first-cell)
      ("alt->" grid-goto-last-cell)
      ("ctrl-home" grid-goto-first-cell)
      ("ctrl-end" grid-goto-last-cell)
      ("ctrl-v" grid-page-down)
      ("alt-v" grid-page-up)
      ("pageup" grid-page-up)
      ("pagedown" grid-page-down)
      ("shift-tab" grid-previous-cell)
      ("shift-up" grid-extend-up)
      ("shift-down" grid-extend-down)
      ("shift-left" grid-extend-left)
      ("shift-right" grid-extend-right)
      ("ctrl-space" grid-select-cells)
      ("ctrl-g" grid-select-cancel)
      ("escape" grid-select-cancel)
      ("ctrl-/" grid-undo)
      ("ctrl-_" grid-undo)
      ("ctrl-z" grid-undo)
      ("cmd-z" grid-undo)
      ("ctrl-shift-/" grid-redo)
      ("ctrl-shift-z" grid-redo)
      ("shift-cmd-z" grid-redo)
      ("ctrl-d" grid-clear)
      ("ctrl-w" grid-cut)
      ("alt-w" grid-yank)
      ("ctrl-y" grid-paste)
      ("ctrl-c ctrl-y" grid-paste-values)
      ("ctrl-c ctrl-v" grid-paste-special)            ; Excel's Ctrl+Alt+V
      ("ctrl-c ctrl-x v" grid-formulas-to-values)
      ("ctrl-s" grid-search-forward)
      ("alt-%" grid-query-replace)
      ("ctrl-alt-%" grid-query-replace-regexp)
      ("ctrl-=" grid-zoom-in)
      ("ctrl--" grid-zoom-out)
      ("ctrl-0" grid-zoom-reset)
      ("cmd-=" grid-zoom-in)
      ("cmd--" grid-zoom-out)
      ("cmd-0" grid-zoom-reset)
      ("ctrl-c '" grid-edit-popup)
      ("ctrl-x g" grid-goto)
      ("ctrl-c ctrl-s" grid-sort-ascending)
      ("ctrl-c ctrl-r" grid-sort-descending)
      ("ctrl-c ctrl-h" grid-toggle-header)
      ("ctrl-c ctrl-z" grid-toggle-freeze)
      ("ctrl-c alt-z" grid-freeze-panes)
      ("ctrl-c z" grid-freeze-first-column)
      ("ctrl-c ctrl-f" grid-formula-bar)
      ("ctrl-c ctrl-t" grid-toggle-view)
      ("f9" grid-recalculate)
      ("ctrl-`" grid-show-formulas)
      ("ctrl-c ctrl-[" grid-trace-precedents)
      ("ctrl-c ctrl-]" grid-trace-dependents)
      ("ctrl-c ctrl-p" grid-next-problem)
      ;; Structure (Emacs has no convention here; C-c prefixed like org tables).
      ("ctrl-c ctrl-o" grid-insert-row-below)
      ("ctrl-c alt-o" grid-insert-row-above)
      ("ctrl-c ctrl-k" grid-delete-row)
      ("ctrl-c ctrl-d" grid-remove-duplicates)
      ("ctrl-c alt-k" grid-delete-column)
      ("ctrl-c ctrl-c" grid-insert-column-right)
      ("ctrl-c >" grid-widen-column)
      ("ctrl-c <" grid-narrow-column)
      ("ctrl-c =" grid-autofit-column)
      ;; Emacs habits.
      ("ctrl-x h" grid-select-all)
      ("ctrl-x u" grid-undo)
      ("ctrl-x ctrl-x" grid-exchange-point-and-mark)
      ("ctrl-l" grid-recenter)
      ("ctrl-r" grid-search-backward)
      ("ctrl-k" grid-kill-to-row-end)
      ("alt-u" grid-upcase)
      ("alt-l" grid-downcase)
      ("alt-c" grid-capitalize)
      ("alt-y" grid-yank-pop)
      ("ctrl-x r k" grid-cut)                         ; rectangles are grid ranges
      ("ctrl-x r y" grid-paste)
      ("ctrl-x r alt-w" grid-yank)
      ("ctrl-alt-i" grid-complete-cell)
      ("ctrl-c j" grid-jump-to-column)
      ;; org-table structure editing.
      ("alt-up" grid-move-row-up)
      ("alt-down" grid-move-row-down)
      ("alt-left" grid-move-column-left)
      ("alt-right" grid-move-column-right)
      ("shift-enter" grid-copy-down)
      ("ctrl-c d" grid-fill-down)                     ; Excel's Ctrl+D
      ("ctrl-c r" grid-fill-right)                    ; Excel's Ctrl+R
      ("ctrl-enter" grid-fill-selection)              ; Excel's Ctrl+Enter
      ("ctrl-c ^" grid-sort-prompt)
      ("ctrl-c ctrl-x h" grid-hide-column)
      ("ctrl-c ctrl-x s" grid-show-columns)
      ;; Narrowing (C-x n, as for text) and filtering.
      ("ctrl-x n n" grid-narrow-to-selection)
      ("ctrl-x n f" grid-filter)
      ("ctrl-x n v" grid-filter-by-value)
      ("ctrl-x n w" grid-widen)
      ;; Export (C-c C-e, like org's export dispatcher).
      ("ctrl-c ctrl-e o" grid-copy-as-org)
      ("ctrl-c ctrl-e m" grid-copy-as-markdown)
      ("ctrl-c ctrl-e j" grid-copy-as-json)
      ("ctrl-c ?" grid-dispatch)
      ("ctrl-c t" helm-grid-sheets)
      ;; Sheets, next to the C-c t picker: add, rename, delete, move.
      ("ctrl-c shift-t a" grid-add-sheet)
      ("ctrl-c shift-t r" grid-rename-sheet)
      ("ctrl-c shift-t d" grid-delete-sheet)
      ("ctrl-c shift-t b" grid-move-sheet-left)
      ("ctrl-c shift-t f" grid-move-sheet-right)))
  ;; Formatting, on Emacs's facemenu prefix (M-o b is bold there too).
  (grid-bind-format km "alt-o"))

(grid-bind-common "grid-mode")
;; Plain-key navigation for Emacs users: RET edits, TAB moves (both handled as
;; actions), and the delete keys clear.
(define-keys "grid-mode"
  '(("enter" grid-edit-end)
    ("tab" grid-next-cell)
    ("backspace" grid-edit-replace)
    ("delete" grid-clear)
    ("f2" grid-edit-end)
    ("up" grid-up)
    ("down" grid-down)
    ("left" grid-left)
    ("right" grid-right)
    ("home" grid-row-start)
    ("end" grid-row-end)))

;; --- Evil overlay -------------------------------------------------------------
(define (grid-bind-vim km)
  (define-keys km
    '(("h" grid-left)
      ("j" grid-down)
      ("k" grid-up)
      ("l" grid-right)
      ("w" grid-next-cell)
      ("b" grid-previous-cell)
      ("shift-w" grid-edge-right)
      ("shift-b" grid-edge-left)
      ("}" grid-edge-down)
      ("{" grid-edge-up)
      ("0" grid-row-start)
      ("^" grid-row-first-nonempty)
      ("$" grid-row-end)
      ("g g" grid-goto-first-row)
      ("shift-g" grid-goto-last-row)
      ("|" grid-goto-column)
      ("ctrl-d" grid-half-page-down)
      ("ctrl-u" grid-half-page-up)
      ("ctrl-f" grid-page-down)
      ("ctrl-b" grid-page-up)
      (":" evil-ex-command)                  ; :w :q … and :12 / :C7 / :B2:D9 to move
      ("/" grid-search-forward)
      ("n" grid-search-next)
      ("shift-n" grid-search-previous)
      ("g %" grid-query-replace)             ; and :s/old/new/ · :%s for the sheet
      ("g &" grid-query-replace-regexp)
      ("i" grid-edit-start)
      ("a" grid-edit-end)
      ("enter" grid-edit-end)
      ("c" grid-edit-replace)
      ("s" grid-edit-replace)
      ("x" grid-clear)
      ("delete" grid-clear)
      ("d d" grid-delete-row)
      ("d c" grid-delete-column)
      ("d u" grid-remove-duplicates)         ; keep the unique rows
      ("o" grid-insert-row-below)
      ("shift-o" grid-insert-row-above)
      ("g o" grid-insert-column-right)
      ("g shift-o" grid-insert-column-left)
      ("v" grid-select-cells)
      ("shift-v" grid-select-rows)
      ("ctrl-v" grid-select-columns)
      ("escape" grid-select-cancel)
      ("y" grid-yank)
      ("p" grid-paste)
      ("z p" grid-paste-values)
      ("z shift-p" grid-paste-special)
      ("z v" grid-formulas-to-values)
      ("d x" grid-cut)
      (">" grid-widen-column)
      ("<" grid-narrow-column)
      ("=" grid-autofit-column)
      ("z >" grid-taller-row)
      ("z <" grid-shorter-row)
      ("shift-s" grid-sort-ascending)
      ("g shift-s" grid-sort-descending)
      ("u" grid-undo)
      ("ctrl-r" grid-redo)
      ("." grid-repeat)
      ("g e" grid-edit-popup)
      ("g n" grid-goto)
      ("g h" grid-toggle-header)
      ("g f" grid-toggle-freeze)
      ("g shift-f" grid-freeze-panes)
      ("z f" grid-freeze-first-column)
      ("g r" grid-toggle-view)
      ("g `" grid-show-formulas)
      ("g [" grid-trace-precedents)
      ("g ]" grid-trace-dependents)
      ("g p" grid-next-problem)
      ("tab" grid-next-cell)
      ("up" grid-up)
      ("down" grid-down)
      ("left" grid-left)
      ("right" grid-right)
      ("?" grid-dispatch)
      ("shift-d" grid-kill-to-row-end)
      ("ctrl-p" grid-yank-pop)               ; evil-paste-pop
      ("g shift-u" grid-upcase)
      ("g u" grid-downcase)
      ("g ~" grid-capitalize)
      ("g c" grid-complete-cell)
      ("g |" grid-jump-to-column)
      ("g s" grid-sort-prompt)
      ("alt-k" grid-move-row-up)
      ("alt-j" grid-move-row-down)
      ("alt-h" grid-move-column-left)
      ("alt-l" grid-move-column-right)
      ("alt-up" grid-move-row-up)
      ("alt-down" grid-move-row-down)
      ("alt-left" grid-move-column-left)
      ("alt-right" grid-move-column-right)
      ("shift-enter" grid-copy-down)
      ("alt-d" grid-fill-down)
      ("alt-r" grid-fill-right)
      ("ctrl-enter" grid-fill-selection)
      ("z z" grid-recenter)
      ("z c" grid-hide-column)
      ("z o" grid-show-columns)
      ("z n" grid-narrow-to-selection)
      ("z w" grid-widen)
      ("g /" grid-filter)
      ("g *" grid-filter-by-value)
      ("g b" grid-toggle-bold)
      ("g t" helm-grid-sheets)
      ;; Sheets, next to the g t picker: add, rename, delete, move.
      ("g shift-t a" grid-add-sheet)
      ("g shift-t r" grid-rename-sheet)
      ("g shift-t d" grid-delete-sheet)
      ("g shift-t h" grid-move-sheet-left)
      ("g shift-t l" grid-move-sheet-right)))
  (grid-bind-format km "alt-o")
  (grid-bind-format km "f"))

(grid-bind-vim "evil-normal:grid-mode")

;; --- Helix overlay ------------------------------------------------------------
;; Selection-first: the same cell motions, with `x`/`X` selecting rows the
;; way they select lines in text, `d` acting on the selection (clear), and
;; `c` replacing it.
;;
;; Multiple cursors, as helix's selections: `C` / `M-C` add a cursor on the
;; cell below / above each one (the new one below the primary becomes the
;; primary), `s` puts one on every selected cell matching a regex (the whole
;; sheet when one cell is selected), `,` keeps only the primary (so does
;; Escape), `M-,` drops the primary, and `(` / `)` rotate which one is
;; primary. Motions move them all; `i` / `a` / `c` edit every cursor's cell
;; at once (the typed text shows in each as you type; a formula's relative
;; references follow each cell, as copy-down moves them) and `d` clears
;; them — each one undo step.
(grid-bind-vim "helix-normal:grid-mode")
(define-keys "helix-normal:grid-mode"
  '(("x" grid-select-rows)
    ("shift-x" grid-select-rows)
    ("d" grid-cut)
    ;; `d` acts at once under helix, so `d d` / `d c` can't be reached: delete
    ;; rows and columns on `g d` / `g D` instead.
    ("g d" grid-delete-row)
    ("g shift-d" grid-delete-column)
    ("g x" grid-remove-duplicates)
    ("c" grid-edit-replace)
    ("g g" grid-goto-first-row)
    ("g e" grid-goto-last-row)
    ("g h" grid-row-start)
    ("g l" grid-row-end)
    ("%" grid-select-all)
    ("shift-u" grid-redo)
    ("shift-c" grid-add-cursor-below)
    ("alt-shift-c" grid-add-cursor-above)
    ("s" grid-select-matching)
    ("," grid-keep-primary-cursor)
    ("alt-," grid-remove-primary-cursor)
    (")" grid-rotate-cursors-forward)
    ("(" grid-rotate-cursors-backward)))

;; A grid switched to its raw text (`grid-toggle-view`) keeps the same key to
;; switch back.
(define-key "grid-text-mode" "ctrl-c ctrl-t" 'grid-toggle-view)

;; The `ge` / `C-c '` popup: a normal text buffer holding one cell's text.
(define-key "grid-cell-edit-mode" "ctrl-c ctrl-c" 'grid-cell-edit-commit)
(define-key "grid-cell-edit-mode" "ctrl-c ctrl-k" 'grid-cell-edit-abort)

;; `5G` jumps to row 5 and `3|` to column 3: these read the count instead of
;; repeating. Every other grid command under a count simply repeats (`3j`).
(for-each set-count-aware! '(grid-goto-last-row grid-goto-column))
