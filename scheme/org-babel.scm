;; requires: core folding bookmarks narrow org-core org-table org-media
;; Org-mode Babel noweb expansion and source block execution.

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
  (if (buffer-read-only?)
      (message "Buffer is read-only")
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
              (message "Inline src executed"))))))


;; ===========================================================================
;; Layer 5b — babel (execute source blocks)
;; ===========================================================================

(define (org--run-src lang body)
  (let* ((key (string-downcase lang))
         (cmd (cond ((or (equal? key "sh") (equal? key "bash") (equal? key "shell")) (list "bash"))
                    ((or (equal? key "python") (equal? key "python3")) (list "python3"))
                    ((equal? key "ruby") (list "ruby"))
                    ((or (equal? key "js") (equal? key "javascript") (equal? key "node")) (list "node"))
                    (else #f))))
    (cond ((or (equal? key "scheme") (equal? key "steel")) (org--run-scheme body))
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
  (if (buffer-read-only?)
      (message "Buffer is read-only")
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
              (message "Block executed"))))))
