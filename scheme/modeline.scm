;; requires:

;; Mode line — the Emacs `mode-line-format` analogue. The bar's *content* lives
;; here in Scheme: an ordered list of segments handed to `set-mode-line-format`.
;; Rust owns only a small vocabulary of live FIELDS (resolved from editor state
;; every frame, since the engine thread can't be called per-frame) plus named
;; SLOTS that Scheme writes on hooks (`set-mode-line-slot`).
;;
;; Both `mode-line-position = "top"` (the default per-pane header bar) and
;; `mode-line-position = "bottom"` (classic Emacs status strip) are driven by
;; `*mode-line-format*` in exact order:
;;   * `(ml-align-right)` splits left-aligned items from right-aligned items.
;;   * `(ml-priority prio seg)` controls when a segment sheds on narrow splits
;;     (`'always`, `'high`, `'medium`, `'low`).
;;   * `(ml-style style seg)` controls how a segment renders in the top header
;;     (`'auto`, `'title`, `'pill`, `'text`, `'muted`, `'git`).
;;
;; Wire encoding — each segment crosses to Rust as one string:
;;   * a bare string  -> an inert literal (bottom-bar separators/parens, or
;;     visible custom text when non-punctuation / styled)
;;   * "kind\tpayload\tface\tprefix\tsuffix\tpriority\tstyle" -> built by the
;;     `ml-*` helpers below. `prefix`/`suffix` wrap the value in the bottom bar
;;     ONLY when non-empty. `face` (a theme face name) colors the span.

(define (ml--sym->str v)
  (if (symbol? v) (symbol->string v) v))

;; Encode one tagged segment. Empty optional strings mean "default / none".
(define (ml--seg kind payload face prefix suffix)
  (string-append kind "\t" payload "\t" face "\t" prefix "\t" suffix "\t\t"))

(define (ml--split-tabs s)
  (let ((len (string-length s)))
    (let loop ((i 0) (start 0) (acc '()))
      (cond
        ((= i len) (reverse (cons (substring s start i) acc)))
        ((char=? (string-ref s i) #\tab)
         (loop (+ i 1) (+ i 1) (cons (substring s start i) acc)))
        (else (loop (+ i 1) start acc))))))

(define (ml--nth lst n)
  (if (= n 0)
      (if (null? lst) "" (car lst))
      (if (null? lst) "" (ml--nth (cdr lst) (- n 1)))))

;; Normalize any segment (including a bare literal string or legacy 5-part
;; token) into a 7-part tagged token and replace field `idx` (5=priority, 6=style).
(define (ml--with-meta seg idx val)
  (let* ((parts (ml--split-tabs seg))
         (v (ml--sym->str val))
         (norm (if (= (length parts) 1)
                   (list "lit" seg "" "" "" "" "")
                   (list (ml--nth parts 0)
                         (ml--nth parts 1)
                         (ml--nth parts 2)
                         (ml--nth parts 3)
                         (ml--nth parts 4)
                         (ml--nth parts 5)
                         (ml--nth parts 6)))))
    (string-append
      (ml--nth norm 0) "\t"
      (ml--nth norm 1) "\t"
      (ml--nth norm 2) "\t"
      (ml--nth norm 3) "\t"
      (ml--nth norm 4) "\t"
      (if (= idx 5) v (ml--nth norm 5)) "\t"
      (if (= idx 6) v (ml--nth norm 6)))))

;; A live field. `name` is one of: modified buffer-name modes evil-mode lsp
;; diagnostics grid grid-cell grid-filter shell-env.
(define (ml-field name) (ml--seg "field" (ml--sym->str name) "" "" ""))
(define (ml-field* name face prefix suffix)
  (ml--seg "field" (ml--sym->str name) (ml--sym->str face) prefix suffix))

;; A named register written elsewhere with `(set-mode-line-slot key value)`.
(define (ml-slot name) (ml--seg "slot" (ml--sym->str name) "" "" ""))
(define (ml-slot* name face prefix suffix)
  (ml--seg "slot" (ml--sym->str name) (ml--sym->str face) prefix suffix))

;; A literal; `ml-text*` colors it (a bare string also works for the default).
(define (ml-text s) s)
(define (ml-text* s face) (ml--seg "lit" s (ml--sym->str face) "" ""))

;; Right-alignment split (Emacs `mode-line-format-right-align` analogue).
;; Items before this render on the left; items after render on the right.
(define (ml-align-right) (ml--seg "align-right" "" "" "" ""))

;; Set the responsive width-shedding priority on any segment (top header):
;; `'always` (<300px+), `'high` (>=300px), `'medium` (>=460px), `'low` (>=680px).
(define (ml-priority priority seg) (ml--with-meta seg 5 priority))

;; Set the top-header visual style on any segment:
;; `'auto`, `'title`, `'pill`, `'text`, `'muted`, or `'git`.
(define (ml-style style seg) (ml--with-meta seg 6 style))

;; The default layout — identical to the Rust fallback:
;;   Left:  evil-mode  modified  buffer-name
;;   Right: diagnostics  alerts  lsp-progress  grid  shell-env  project  git  modes  lsp
;; Reorder, drop, restyle, move across `(ml-align-right)`, or add slots here to
;; taste. Held in a global so modules loaded later can contribute segments via
;; `mode-line-add-segment` / `mode-line-add-left-segment`.
(define *mode-line-format*
 (list (ml-field* 'evil-mode "" "" "  ")
       (ml-field 'modified)
       "  "
       (ml-field 'buffer-name)
       (ml-align-right)
       (ml-field* 'diagnostics "" "  " "")
       (ml-slot* "multiplexer-focus" "magit-label-new" "  [" "]")
       (ml-field* 'grid-filter "warning" "  [" "]")
       (ml-slot* "lsp-progress" "" "  [" "]")       ; server $/progress (indexing …)
       (ml-field* 'grid-cell "" "  " "")            ; grid cursor: C7 · int
       (ml-field* 'grid "" "  " "")                 ; grid range: count · sum · avg …
       (ml-field* 'shell-env "magit-label-new" "  [" "]")
       (ml-slot* "project" "" "  [" "]")
       (ml-slot* "git" "magit-branch" "  git:" "")
       "  ("
       (ml-field 'modes)
       ")"
       (ml-field* 'lsp "" "  lsp " "")))

;; Wrap the Rust primitive so user calls to `(set-mode-line-format segs)` also
;; update `*mode-line-format*` — keeping subsequent `mode-line-add-segment` and
;; `mode-line-add-left-segment` calls in sync with custom layouts.
(define mode-line--set-format-prim set-mode-line-format)
(define (set-mode-line-format segs)
  (set! *mode-line-format* segs)
  (mode-line--set-format-prim segs))

(set-mode-line-format *mode-line-format*)

;; Append a segment to the mode line (right side by default) and re-apply.
;; Example:
;;   (mode-line-add-segment (ml-priority 'high (ml-style 'pill (ml-slot* "agent" "evil-insert" "  " ""))))
;; Idempotent: re-adding the same segment (a reload) is a no-op.
(define (mode-line-add-segment seg)
  (unless (member seg *mode-line-format*)
    (set-mode-line-format (append *mode-line-format* (list seg)))))

;; Insert a segment into the left group (just before `(ml-align-right)`, or at
;; the end if no alignment split is present) and re-apply. Idempotent.
(define (mode-line-add-left-segment seg)
  (unless (member seg *mode-line-format*)
    (let ((align (ml-align-right)))
      (let loop ((rest *mode-line-format*) (before '()))
        (cond
          ((null? rest)
           (set-mode-line-format (append *mode-line-format* (list seg))))
          ((string=? (car rest) align)
           (set-mode-line-format
             (append (reverse before) (cons seg rest))))
          (else
           (loop (cdr rest) (cons (car rest) before))))))))
