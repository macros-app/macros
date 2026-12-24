;; requires: core fundamental tabulated

;; ibuffer — a tabulated buffer manager, the Macros port of Emacs `ibuffer`.
;; Lists every open buffer with its type; RET switches to it, d/x kills it, g
;; refreshes. Built entirely on tabulated-list (scheme/tabulated.scm) — no new
;; Rust. Bound to C-x C-b (the traditional list-buffers key).

;; Buffer names are (possibly uniquified `name<dir>`) basenames, so classify by
;; remote multiplexer host first, then the buffer's visited path; fileless buffers have "".
(define (ibuffer-type name)
  (let ((host (multiplexer-remote-buffer-host name)))
    (if (not (equal? host ""))
        (string-append "remote (" host ")")
        (let ((path (buffer-file-name-of name)))
          (cond ((equal? path "") "special")
                ((file-directory? path) "dir")
                ((file-exists? path) "file")
                (else "special"))))))

;; Buffers killed from within this view. `kill-buffer-named` is queued, so the
;; `buffer-names` snapshot in the same command still lists the killed buffer —
;; we filter it out here so it disappears immediately. Cleared on (re)open and
;; on `g`: a modified file buffer's kill waits on a yes/no prompt, and if that's
;; declined the buffer must come back on the next refresh.
(define *ibuffer-killed* '())

(define (ibuffer-rows)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        ;; Remote-focused mode: show only the focused host's buffers (clean view).
        (let loop ((rs (multiplexer-remote-buffers)) (acc '()))
          (if (null? rs)
              (reverse acc)
              (let* ((r (car rs))
                     (alias (nth r 0))
                     (full  (nth r 1))
                     (kind  (nth r 3)))
                (loop (cdr rs)
                      (if (equal? alias focused)
                          (cons (list full (list full (string-append "remote (" alias ", " kind ")")))
                                acc)
                          acc)))))
        (let* ((local-names (filter (lambda (n) (not (member n *ibuffer-killed*))) (buffer-names)))
               (local-rows (map (lambda (n) (list n (list n (ibuffer-type n)))) local-names))
               (remote-rows
                 (let loop ((rs (multiplexer-remote-buffers)) (acc '()))
                   (if (null? rs)
                       (reverse acc)
                       (let* ((r (car rs))
                              (alias (nth r 0))
                              (full  (nth r 1)))
                         (loop (cdr rs)
                               (if (member full local-names)
                                   acc
                                   (cons (list full (list full (string-append "remote (" alias ")")))
                                         acc))))))))
          (append local-rows remote-rows)))))

(define (ibuffer-open id)
  (if (member id (buffer-names))
      (switch-to-buffer id)
      (let loop ((rs (multiplexer-remote-buffers)))
        (cond
          ((null? rs) (switch-to-buffer id))
          ((equal? (nth (car rs) 1) id)
           (multiplexer-open-remote-buffer (nth (car rs) 0) (nth (car rs) 2)))
          (else (loop (cdr rs)))))))

;; (Re)draw the *Ibuffer* list.
(define (ibuffer-refresh)
  (tabulated-render
    "*Ibuffer*" "ibuffer-mode"
    (list (list "Buffer" 56) (list "Type" #f))
    (ibuffer-rows)
    ibuffer-open))

;; g : forget optimistic kills (the snapshot has caught up by now) and redraw.
(define (ibuffer-revert)
  (set! *ibuffer-killed* '())
  (ibuffer-refresh))

;; d / x : kill the open local/subscribed buffer on the current line, then refresh.
(define (ibuffer-kill)
  (let ((row (tabulated-row-at-point)))
    (when row
      (let ((id (row-id row)))
        (if (member id (buffer-names))
            (begin
              (kill-buffer-named id)
              (set! *ibuffer-killed* (cons id *ibuffer-killed*))
              (ibuffer-refresh))
            (message (string-append id " is not open locally (not killed on host)")))))))

;; Open the buffer manager (fresh — forget any prior kills).
(define (ibuffer)
  (set! *ibuffer-killed* '())
  (ibuffer-refresh))

;; f : toggle remote-focused mode (focuses the remote host of the row under point
;; when on a remote buffer row, otherwise the first connected host).
(define (ibuffer-toggle-focus)
  (if (not (equal? (multiplexer-focused-host) ""))
      (multiplexer-focus-host "")
      (let* ((hosts (multiplexer-connected-hosts))
             (row (tabulated-row-at-point))
             (row-host (if row (multiplexer-remote-buffer-host (row-id row)) ""))
             (row-host-live (and (not (equal? row-host ""))
                                 (any? (lambda (h) (equal? (nth h 0) row-host)) hosts))))
        (cond
          (row-host-live (multiplexer-focus-host row-host))
          ((null? hosts) (message "No connected remote hosts to focus"))
          (else (multiplexer-focus-host (nth (car hosts) 0)))))))

(tabulated-setup-keys "ibuffer-mode")
(define-key "ibuffer-mode" "d" 'ibuffer-kill)
(define-key "ibuffer-mode" "x" 'ibuffer-kill)
(define-key "ibuffer-mode" "g" 'ibuffer-revert)
(define-key "ibuffer-mode" "f" 'ibuffer-toggle-focus)
(define-key "fundamental" "ctrl-x ctrl-b" 'ibuffer)
(register-command 'ibuffer)
