;; requires: core fundamental

;; Helm — a generic selection framework (the behaviour is in Rust; sources,
;; actions, and applications are written in Scheme). These keys are active only
;; during a Helm session; arrows / RET / C-g are handled as well.
(define-key "helm" "ctrl-n" 'helm-next)
(define-key "helm" "ctrl-p" 'helm-previous)
;; C-SPC marks the candidate for multi-select; RET then acts on every marked one.
(define-key "helm" "ctrl-space" 'helm-mark)
;; TAB completes/descends (handled in Rust); M-a opens the action menu for
;; sources that offer more than one action.
(define-key "helm" "alt-a" 'helm-actions)

;; Candidate annotations (marginalia): a candidate may be a bare string, or a
;; `(candidate annotation)` pair. The annotation renders dimmed and right-aligned
;; in the Helm panel; only the candidate string is matched on and passed to the
;; action. A dynamic source's function may return the same pair form. Example:
;;   (list (list "ada" "engineer") "alan" (list "grace" "admiral"))

;; A buffer picker — a Helm application written entirely in Scheme on top of two
;; Rust primitives: `(buffer-names)` queries the open buffers, and
;; `switch-to-buffer` is the action. A second action (M-a → Kill) lets you close
;; buffers from the list, like Emacs `helm-buffers-list`. Special buffers (names
;; like *scratch*) carry a dimmed "special" annotation — a marginalia-style hint.
(define (helm-buffer-candidate b)
  (let ((host (multiplexer-remote-buffer-host b)))
    (cond ((not (equal? host "")) (list b (string-append "remote:" host)))
          ((starts-with? b "*")   (list b "special"))
          (else b))))

;; Open a `host:name` remote buffer candidate from `helm-buffers`.
(define (helm-open-remote-buffer sel)
  (let ((parts (split-many sel ":")))
    (if (>= (length parts) 2)
        (let* ((alias (car parts))
               (remote-name (string-join (cdr parts) ":")))
          (multiplexer-open-remote-buffer alias remote-name))
        (switch-to-buffer sel))))

;; Build one Helm source for remote host `alias`, with `host:name` candidates
;; and dimmed kind marginalia (`text`, `special`, `term`, `grid`, `hex`).
(define (helm-remote-source-for alias all-remote)
  (let* ((focused (equal? alias (multiplexer-focused-host)))
         (title (if focused
                    (string-append "Remote: " alias " (focused)")
                    (string-append "Remote: " alias)))
         (cands (map (lambda (rb)
                       (list (nth rb 1) (nth rb 3)))
                     (filter (lambda (rb) (equal? (nth rb 0) alias))
                             all-remote))))
    (list title
          cands
          (list (list "Open remote buffer" 'helm-open-remote-buffer)))))

;; Build one Helm source per connected remote host.
(define (helm-remote-buffer-sources)
  (let ((hosts (multiplexer-connected-hosts))
        (all-remote (multiplexer-remote-buffers)))
    (map (lambda (h) (helm-remote-source-for (nth h 0) all-remote))
         hosts)))

;; Open Helm scoped strictly to remote buffers on host `alias`.
(define (helm-remote-buffers-for alias)
  (helm (list (helm-remote-source-for alias (multiplexer-remote-buffers)))))

;; Build Helm sources for local buffers grouped by workspace tab group. Each
;; tab group becomes a source header with its buffers indented underneath; any
;; remaining live buffers not shown in a tab group pane appear under
;; "Other Buffers". The 5th source element passes the tab group id so selecting
;; a buffer shifts to that tab group instead of moving it into the current pane.
(define (helm-local-buffer-sources actions)
  (let ((all-names (buffer-names))
        (groups (tab-groups)))
    (if (null? groups)
        (list (list "Default" (map helm-buffer-candidate all-names) actions))
        (let* ((multi? (> (length groups) 1))
               (group-sources
                 (let loop ((gs groups) (acc '()))
                   (if (null? gs)
                       (reverse acc)
                       (let* ((g (car gs))
                              (id (nth g 0))
                              (label (nth g 1))
                              (active? (nth g 2))
                              (bufs (filter (lambda (b) (member b all-names)) (nth g 3)))
                              (title (if (and multi? active?)
                                         (string-append label " (active)")
                                         label)))
                         (loop (cdr gs)
                               (if (null? bufs)
                                   acc
                                   (cons (list title (map helm-buffer-candidate bufs) actions #f id)
                                         acc)))))))
               (grouped-names
                 (let loop ((gs groups) (acc '()))
                   (if (null? gs)
                       acc
                       (loop (cdr gs) (append acc (nth (car gs) 3))))))
               (others (filter (lambda (b) (not (member b grouped-names))) all-names))
               (other-sources
                 (if (null? others)
                     '()
                     (list (list "Other Buffers" (map helm-buffer-candidate others) actions)))))
          (append group-sources other-sources)))))

(define (helm-buffers)
  (let* ((focused (multiplexer-focused-host))
         (actions (list (list "Switch to buffer" 'switch-to-buffer)
                        (list "Kill buffer"      'kill-buffer-named)))
         (local-srcs (helm-local-buffer-sources actions)))
    (if (not (equal? focused ""))
        (let* ((all-remote (multiplexer-remote-buffers))
               (focused-src (helm-remote-source-for focused all-remote))
               (other-hosts (filter (lambda (h) (not (equal? (nth h 0) focused)))
                                    (multiplexer-connected-hosts)))
               (other-srcs (map (lambda (h) (helm-remote-source-for (nth h 0) all-remote))
                                other-hosts)))
          (helm (cons focused-src
                      (append other-srcs local-srcs))))
        (helm (append local-srcs (helm-remote-buffer-sources))))))

;; Familiar aliases (Emacs names) for the same picker.
(define (helm-buffers-list) (helm-buffers))
(define (helm-mini)         (helm-buffers))
(define (list-buffers)      (helm-buffers))

;; Interactive tab-group switcher: pick a workspace tab group by its label
;; (with its buffers shown as dimmed marginalia) and switch directly to it.
(define (helm--switch-tab-group-by-label label)
  (let loop ((gs (tab-groups)))
    (cond
      ((null? gs) (message (string-append "No tab group named " label)))
      ((equal? (nth (car gs) 1) label) (switch-tab-group (nth (car gs) 0)))
      (else (loop (cdr gs))))))

(define (tab-group-switch)
  (let ((groups (tab-groups)))
    (if (null? groups)
        (message "No tab groups")
        (let ((cands
                (map (lambda (g)
                       (let* ((label (nth g 1))
                              (active? (nth g 2))
                              (bufs (nth g 3))
                              (summary (string-join bufs ", "))
                              (ann (if active?
                                       (if (equal? summary "")
                                           "active"
                                           (string-append "active · " summary))
                                       summary)))
                         (if (equal? ann "") label (list label ann))))
                     groups)))
          (helm (list (list "Tab Groups" cands 'helm--switch-tab-group-by-label)))))))

;; Make C-x b the Helm buffer picker (overrides the minibuffer switch-buffer).
(define-key "fundamental" "ctrl-x b" 'helm-buffers)

;; Typed paths go through `expand-file-name` (core.scm), so you can jump
;; elsewhere without first deleting the pre-filled prefix: a "~" or "//"
;; SHADOWS everything before it (Emacs `file-name-shadow`).

;; A DYNAMIC directory source: `find-file-candidates` lists `(directory-of
;; pattern)` and re-runs as you type. `list-directory` marks directories with a
;; trailing "/", which is how TAB / RET know to descend into a folder. The
;; pattern is first run through `expand-file-name` so "~/" / "//" shortcuts work.
(define (find-file-candidates pattern)
  (list-directory
    (directory-of
      (expand-file-name
        (if (equal? pattern "") (path-join (buffer-directory) "") pattern)))))

;; True if remote host `alias` currently has a live connected session.
(define (helm--multiplexer-host-connected? alias)
  (any? (lambda (h) (and (equal? (nth h 0) alias) (nth h 2)))
        (multiplexer-connected-hosts)))

;; Active remote target for context-aware file commands: explicit remote-focused
;; host first, else the current buffer's connected remote host (TRAMP-style), else "".
(define (helm--multiplexer-target-host)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        focused
        (let ((buf-host (multiplexer-remote-buffer-host (current-buffer))))
          (if (and (not (equal? buf-host "")) (helm--multiplexer-host-connected? buf-host))
              buf-host
              "")))))

(define *helm-remote-find-host* "")
(define (helm--open-remote-file-cb path)
  (let ((trimmed (trim path)))
    (when (and (not (equal? trimmed "")) (not (equal? *helm-remote-find-host* "")))
      (multiplexer-open-remote-file *helm-remote-find-host* trimmed))))

(define (helm--prompt-remote-file host)
  (let* ((cwd (multiplexer-host-cwd host))
         (initial (if (equal? cwd "")
                      ""
                      (if (ends-with? cwd "/") cwd (string-append cwd "/")))))
    (set! *helm-remote-find-host* host)
    (read-string (string-append "Find file on " host ": ")
                 'helm--open-remote-file-cb
                 initial)))

;; C-x C-f: when in remote-focused mode (or visiting a remote buffer), opens a
;; file on that remote host; otherwise opens the local Helm file navigator.
(define (helm-find-files)
  (let ((remote-host (helm--multiplexer-target-host)))
    (if (not (equal? remote-host ""))
        (helm--prompt-remote-file remote-host)
        (helm-from (path-join (buffer-directory) "")
                   (list (list "Files" "find-file-candidates" "open-file"))))))
(define-key "fundamental" "ctrl-x ctrl-f" 'helm-find-files)

;; C-x f: open/create a file by an arbitrary path (remote-aware when focused or
;; visiting a remote buffer; local minibuffer with TAB completion otherwise).
(define (helm-find-file-prompt)
  (let ((remote-host (helm--multiplexer-target-host)))
    (if (not (equal? remote-host ""))
        (helm--prompt-remote-file remote-host)
        (find-file))))
(define-key "fundamental" "ctrl-x f" 'helm-find-file-prompt)

;; --- A fully Scheme-driven Helm: filtering in Scheme ------------------------
;; A normal dynamic source returns a POOL and Rust filters it by the pattern. A
;; SELF-FILTERED source — written `(list 'raw "fn")` — is shown verbatim: "fn"
;; re-runs per keystroke and Rust does no further filtering, so Scheme alone
;; decides what (and in what order) to show. `(fuzzy-match pattern candidates)`
;; ranks with the same nucleo matcher Helm uses, but in Rust, so per-keystroke
;; filtering stays fast even on large lists. Together they let you build Helm-
;; like pickers entirely in Scheme. Demo — a recentf picker filtered in Scheme:
(define (recentf-fuzzy pattern) (fuzzy-match pattern *recentf*))
(define (helm-recentf-live)
  (helm (list (list "Recent files" (list 'raw "recentf-fuzzy") 'open-file))))

;; A source can also offer MULTIPLE actions — a list of (label fn) pairs. RET
;; runs the first; M-a opens an action menu for the rest (acting on every
;; C-SPC-marked candidate, or the selected one):
;;   (helm (list (list "Files" "find-file-candidates"
;;                 (list (list "open" "open-file")
;;                       (list "insert path" "insert")))))

;; Another example, to show the shape of a Helm app: name + candidates + action.
;; (define (open-greeting who) (message (string-append "hello, " who)))
;; (define (helm-greet)
;;   (helm (list (list "People" (list "ada" "alan" "grace") "open-greeting"))))

;; --- helm-recentf: recently visited files -----------------------------------
;; find-file-hook fires after the new buffer is active, so (buffer-file-name) is
;; the path it visits ((current-buffer) is only the uniquified basename). Keep
;; real files (skip *scratch*, *magit*, …).
(define *recentf* '())
(define *recentf-max* 50)
(define (recentf-track)
  (let ((f (buffer-file-name)))
    (when (and (not (equal? f "")) (file-exists? f))
      (set! *recentf* (mru-push f *recentf* *recentf-max*)))))
(add-hook "find-file-hook" "recentf-track")
(define (helm-recentf)
  (helm (list (list "Recent files" *recentf* 'open-file))))

;; --- helm-occur: live line search of the current buffer ---------------------
;; All lines become "N: text" candidates, N 1-based like the line-number
;; gutter; Helm's fuzzy filter narrows them as you type, and the action jumps
;; to line N. Shared by helm-imenu.
(define (buffer-lines-numbered)
  (let loop ((lines (buffer-lines)) (n 1) (acc '()))
    (if (null? lines)
        (reverse acc)
        (loop (cdr lines) (+ n 1)
              (cons (string-append (int->string n) ": " (car lines)) acc)))))
(define (helm-occur-goto sel)
  (let ((parts (split-many sel ":")))
    (when (>= (string-match "^[0-9]" (car parts)) 0)
      (goto-line (- (string->number (car parts)) 1)))))  ; goto-line is 0-based
(define (helm-occur)
  (helm (list (list "Occur" (buffer-lines-numbered) 'helm-occur-goto))))

;; --- helm-imenu: jump to a definition in the current buffer -----------------
;; A language-agnostic scan for common definition forms; reuses helm-occur-goto.
(define (imenu-name line)
  (let ((m (regexp-captures
             "^\\s*\\(?(?:define|defun|fn|def|function|func|fun|class|struct|type|impl|trait|enum|interface|module|package)\\s+\\(?([A-Za-z0-9_*!?<>=.+-]+)"
             line)))
    (if (null? m) #f (nth m 1))))
(define (imenu-candidates)
  (let loop ((lines (buffer-lines)) (n 1) (acc '()))
    (if (null? lines)
        (reverse acc)
        (let ((nm (imenu-name (car lines))))
          (loop (cdr lines) (+ n 1)
                (if nm (cons (string-append (int->string n) ": " nm) acc) acc))))))
(define (helm-imenu)
  (helm (list (list "Imenu" (imenu-candidates) 'helm-occur-goto))))

;; Bindings: C-x C-r recentf, M-s o occur (Emacs occur prefix). imenu is
;; M-x-only so it doesn't clobber alt-i (completion-at-point).
(define-key "fundamental" "ctrl-x ctrl-r" 'helm-recentf)
(define-key "fundamental" "alt-s o" 'helm-occur)

;; M-x discoverability for the helm entry points.
(register-command 'helm-buffers)
(register-command 'helm-buffers-list)
(register-command 'helm-mini)
(register-command 'list-buffers)
(register-command 'tab-group-switch)
(register-command 'helm-find-files)
(register-command 'helm-find-file-prompt)
(register-command 'helm-recentf)
(register-command 'helm-recentf-live)
(register-command 'helm-occur)
(register-command 'helm-imenu)
