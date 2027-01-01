;; requires: core folding bookmarks narrow org-core
;; Org-mode inline images and LaTeX fragment previews.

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
