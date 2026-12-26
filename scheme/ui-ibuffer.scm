;; requires: core fundamental tabulated

;; ibuffer — a tabulated, tab-group-aware buffer manager (Macros port of Emacs
;; `ibuffer`). Lists buffers grouped under their workspace tab group names with
;; indented buffer names underneath; RET shifts to the buffer's tab group (or
;; switches directly to a tab group when pressed on its header), d/x kills a
;; buffer, s sorts within groups, g refreshes. Bound to C-x C-b.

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

;; Within-group sort state: #f (natural pane/buffer order), or (col-idx . desc?).
(define *ibuffer-sort* #f)

(define (ibuffer-sort-group rows)
  (if (not *ibuffer-sort*)
      rows
      (let* ((col (car *ibuffer-sort*))
             (desc (cdr *ibuffer-sort*))
             (sorted (sort-by (lambda (r) (trim (nth (row-cells r) col)))
                              string<?
                              rows)))
        (if desc (reverse sorted) sorted))))

(define (ibuffer-header-row id title kind)
  (list id (list title kind) "tabulated-header"))

(define (ibuffer-local-row ws-id name)
  (let ((row-id (if ws-id
                    (list 'tab-buf ws-id name)
                    (list 'buf name))))
    (list row-id (list (string-append "  " name) (ibuffer-type name)))))

(define (ibuffer-group-remote-rows local-names)
  (let* ((all-remote (multiplexer-remote-buffers))
         (unopened (filter (lambda (r) (not (member (nth r 1) local-names))) all-remote))
         (aliases
           (let loop ((rs unopened) (acc '()))
             (if (null? rs)
                 (reverse acc)
                 (let ((alias (nth (car rs) 0)))
                   (loop (cdr rs)
                         (if (member alias acc) acc (cons alias acc))))))))
    (let loop ((as aliases) (acc '()))
      (if (null? as)
          acc
          (let* ((alias (car as))
                 (entries (filter (lambda (r) (equal? (nth r 0) alias)) unopened))
                 (header (ibuffer-header-row (list 'section (string-append "Remote: " alias))
                                             (string-append "Remote: " alias)
                                             "remote host"))
                 (rows (ibuffer-sort-group
                         (map (lambda (r)
                                (let ((full (nth r 1))
                                      (rname (nth r 2)))
                                  (list (list 'remote alias full rname)
                                        (list (string-append "  " full)
                                              (string-append "remote (" alias ")")))))
                              entries))))
            (loop (cdr as) (append acc (cons header rows))))))))

(define (ibuffer-rows)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        ;; Remote-focused mode: show only the focused host's buffers under its header.
        (let* ((entries (filter (lambda (r) (equal? (nth r 0) focused))
                                (multiplexer-remote-buffers)))
               (header (ibuffer-header-row (list 'section (string-append "Remote: " focused))
                                           (string-append "Remote: " focused)
                                           "remote host (focused)"))
               (rows (ibuffer-sort-group
                       (map (lambda (r)
                              (let ((alias (nth r 0))
                                    (full  (nth r 1))
                                    (rname (nth r 2))
                                    (kind  (nth r 3)))
                                (list (list 'remote alias full rname)
                                      (list (string-append "  " full)
                                            (string-append "remote (" alias ", " kind ")")))))
                            entries))))
          (if (null? rows) '() (cons header rows)))
        (let* ((local-names (filter (lambda (n) (not (member n *ibuffer-killed*))) (buffer-names)))
               (groups (tab-groups))
               (local-section
                 (if (null? groups)
                     (if (null? local-names)
                         '()
                         (cons (ibuffer-header-row (list 'section "Default") "Default" "tab group")
                               (ibuffer-sort-group
                                 (map (lambda (n) (ibuffer-local-row #f n)) local-names))))
                     (let* ((multi? (> (length groups) 1))
                            (group-blocks
                              (let loop ((gs groups) (acc '()))
                                (if (null? gs)
                                    acc
                                    (let* ((g (car gs))
                                           (ws-id (nth g 0))
                                           (label (nth g 1))
                                           (active? (nth g 2))
                                           (bufs (filter (lambda (n) (member n local-names))
                                                         (nth g 3)))
                                           (kind (if (and multi? active?)
                                                     "tab group (active)"
                                                     "tab group"))
                                           (header (ibuffer-header-row (list 'tab-group ws-id)
                                                                       label
                                                                       kind))
                                           (rows (ibuffer-sort-group
                                                   (map (lambda (n) (ibuffer-local-row ws-id n))
                                                        bufs))))
                                      (loop (cdr gs)
                                            (if (null? rows)
                                                acc
                                                (append acc (cons header rows))))))))
                            (grouped-names
                              (let loop ((gs groups) (acc '()))
                                (if (null? gs)
                                    acc
                                    (loop (cdr gs) (append acc (nth (car gs) 3))))))
                            (others (filter (lambda (n) (not (member n grouped-names)))
                                            local-names))
                            (other-block
                              (if (null? others)
                                  '()
                                  (cons (ibuffer-header-row (list 'section "Other Buffers")
                                                            "Other Buffers"
                                                            "other")
                                        (ibuffer-sort-group
                                          (map (lambda (n) (ibuffer-local-row #f n)) others))))))
                       (append group-blocks other-block))))
               (remote-section (ibuffer-group-remote-rows local-names)))
          (append local-section remote-section)))))

(define (ibuffer-open id)
  (if (pair? id)
      (let ((tag (car id)))
        (cond
          ((eq? tag 'tab-group) (switch-tab-group (nth id 1)))
          ((eq? tag 'tab-buf)   (switch-to-buffer-in-tab-group (nth id 1) (nth id 2)))
          ((eq? tag 'buf)       (switch-to-buffer (nth id 1)))
          ((eq? tag 'remote)
           (let ((alias (nth id 1))
                 (full  (nth id 2))
                 (rname (nth id 3)))
             (if (member full (buffer-names))
                 (switch-to-buffer full)
                 (multiplexer-open-remote-buffer alias rname))))
          (else #f)))
      (switch-to-buffer id)))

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

;; s : cycle within-group sort (Buffer asc/desc, Type asc/desc, natural) while
;; keeping each tab group header pinned above its indented buffers.
(define (ibuffer-sort)
  (let ((next
          (cond
            ((not *ibuffer-sort*)           (cons 0 #f))
            ((equal? *ibuffer-sort* (cons 0 #f)) (cons 0 #t))
            ((equal? *ibuffer-sort* (cons 0 #t)) (cons 1 #f))
            ((equal? *ibuffer-sort* (cons 1 #f)) (cons 1 #t))
            (else #f))))
    (set! *ibuffer-sort* next)
    (ibuffer-refresh)
    (message
      (cond
        ((not next)                 "Sorted by tab group order")
        ((equal? next (cons 0 #f))  "Sorted by Buffer (asc)")
        ((equal? next (cons 0 #t))  "Sorted by Buffer (desc)")
        ((equal? next (cons 1 #f))  "Sorted by Type (asc)")
        (else                       "Sorted by Type (desc)")))))

;; d / x : kill the open local/subscribed buffer on the current line, then refresh.
(define (ibuffer-kill)
  (let ((row (tabulated-row-at-point)))
    (when row
      (let* ((id (row-id row))
             (target
               (cond
                 ((not (pair? id))         id)
                 ((eq? (car id) 'tab-buf)  (nth id 2))
                 ((eq? (car id) 'buf)      (nth id 1))
                 ((eq? (car id) 'remote)   (nth id 2))
                 (else #f))))
        (cond
          ((not target)
           (message "Move point to a buffer row to kill"))
          ((member target (buffer-names))
           (begin
             (kill-buffer-named target)
             (set! *ibuffer-killed* (cons target *ibuffer-killed*))
             (ibuffer-refresh)))
          (else
           (message (string-append target " is not open locally (not killed on host)"))))))))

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
             (row-host
               (if (not row)
                   ""
                   (let ((id (row-id row)))
                     (cond
                       ((and (pair? id) (eq? (car id) 'remote))  (nth id 1))
                       ((and (pair? id) (eq? (car id) 'tab-buf)) (multiplexer-remote-buffer-host (nth id 2)))
                       ((and (pair? id) (eq? (car id) 'buf))     (multiplexer-remote-buffer-host (nth id 1)))
                       ((string? id)                             (multiplexer-remote-buffer-host id))
                       (else "")))))
             (row-host-live (and (not (equal? row-host ""))
                                 (any? (lambda (h) (equal? (nth h 0) row-host)) hosts))))
        (cond
          (row-host-live (multiplexer-focus-host row-host))
          ((null? hosts) (message "No connected remote hosts to focus"))
          (else (multiplexer-focus-host (nth (car hosts) 0)))))))

(tabulated-setup-keys "ibuffer-mode")
(define-key "ibuffer-mode" "s" 'ibuffer-sort)
(define-key "ibuffer-mode" "d" 'ibuffer-kill)
(define-key "ibuffer-mode" "x" 'ibuffer-kill)
(define-key "ibuffer-mode" "g" 'ibuffer-revert)
(define-key "ibuffer-mode" "f" 'ibuffer-toggle-focus)
(define-key "fundamental" "ctrl-x ctrl-b" 'ibuffer)
(register-command 'ibuffer)
