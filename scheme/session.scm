;; requires: core hooks persistence perspectives

;; session.scm — survive a restart (Emacs `savehist-mode` + `desktop-save-mode`).
;;
;;   * savehist : minibuffer history, search ring, M-x command history and
;;                (opt-out) the kill ring → ~/.config/macros/savehist
;;   * desktop  : open file buffers + point, open local terminals + working
;;                directory, the window split tree (which buffer in which pane,
;;                split ratios, selected window, tab groups) and the current
;;                perspective → ~/.config/macros/desktop
;;
;; Both are saved on quit (`kill-emacs-hook`, run synchronously by the editor
;; before it exits) and every `*session-autosave-ms*` (a timer, so a crash loses
;; at most a few minutes), and restored at startup from `after-init-hook` — which
;; the editor runs once the bundled runtime, Settings, AND your init.scm have
;; loaded, before the window is revealed. `savehist` is on by default; desktop
;; restore/save is off by default and controlled by the
;; `restore-last-opened-files` option (Settings → General → Restore Last Opened
;; Files) or `desktop-save-mode` in init.scm:
;;
;;   (savehist-mode #f)                         ; don't save/restore histories at all
;;   (savehist-save-kill-ring #f)               ; keep histories, but never write kills to disk
;;   (savehist-set-max 500)                     ; entries kept per history ring
;;   (set-option "restore-last-opened-files" #t) ; restore open files + windows on launch
;;   (desktop-save-mode #t)                     ; equivalent helper for init.scm
;;
;; (Set these via the functions, not `set!` — a cross-file `set!` never reaches
;; this file's readers; see steel-language gotchas.)
;;
;; The desktop is skipped when the editor was launched on explicit files, and
;; only the first window of a process restores/saves it (a `cmd-n` window starts
;; clean). Files that no longer exist are skipped silently; panes that showed a
;; non-restorable special buffer (*compilation*, magit) are dropped, their split
;; collapsing onto the sibling. Local terminals reopen in their saved working
;; directory.
;;
;; Rust side (src/script/session.rs + src/editor/session.rs): the rings and the
;; layout are published on demand — `(session-refresh 'callback)` publishes, then
;; calls `callback`, which reads `(session-ring …)`, `(session-file-buffers)`,
;; `(session-terminal-buffers)` and `(window-layout)`; `set-session-ring!`,
;; `restore-file-buffers`, `restore-terminal-buffers` and `set-window-layout`
;; restore. Requires persistence.scm (`persistence-dir`) and perspectives.scm
;; (`perspective-current`).

;; --- line escaping --------------------------------------------------------------
;; Ring entries (kills especially) contain newlines/tabs; the files are one record
;; per line, tab-separated. Escape \ → \\, newline → \n, tab → \t. Unescaping
;; parks literal backslashes on a \x01 sentinel first so "\\n" round-trips; the
;; sentinel itself is stripped from entries on the way out.
(define *session-sentinel* (string (integer->char 1)))

(define (session-escape s)
  (string-replace
    (string-replace
      (string-replace
        (string-replace
          (string-replace s *session-sentinel* "")
          "\\" "\\\\")
        "\n" "\\n")
      "\r" "\\r")
    "\t" "\\t"))

(define (session-unescape s)
  (string-replace
    (string-replace
      (string-replace
        (string-replace
          (string-replace s "\\\\" *session-sentinel*)
          "\\n" "\n")
        "\\r" "\r")
      "\\t" "\t")
    *session-sentinel* "\\"))

;; =============================================================================
;; savehist
;; =============================================================================

(define *savehist-enabled* #t)
(define *savehist-max* 300)              ; entries kept per ring
(define *savehist-kill-ring* #t)         ; persist the kill ring? (may hold secrets)
(define *savehist-kill-ring-max* 60)     ; kills kept on disk
(define *savehist-kill-entry-max* 8192)  ; longer kills are not written
(define *savehist-rings* (list "minibuffer" "search" "command" "kill"))

(define (savehist-file) (persistence-file "savehist"))

;; Configuration (call from init.scm).
(define (savehist-mode on) (set! *savehist-enabled* on))
(define (savehist-set-max n) (set! *savehist-max* n))
(define (savehist-save-kill-ring on . rest)
  (set! *savehist-kill-ring* on)
  (when (not (null? rest)) (set! *savehist-kill-ring-max* (car rest))))

;; The entries of `ring` worth writing, oldest first, already bounded.
(define (savehist-entries ring items)
  (if (equal? ring "kill")
      (if *savehist-kill-ring*
          (take-last
            (filter (lambda (s) (<= (string-length s) *savehist-kill-entry-max*)) items)
            *savehist-kill-ring-max*)
          '())
      (take-last items *savehist-max*)))

;; ring name -> entries (oldest first) ⇒ the file text: one "ring<TAB>entry"
;; line per entry. Pure (the caller passes the rings), so it's testable.
(define (savehist-serialize rings)
  (join-lines
    (cons "# macros savehist v1"
          (apply append
                 (map (lambda (kv)
                        (map (lambda (e) (string-append (car kv) "\t" (session-escape e)))
                             (savehist-entries (car kv) (cdr kv))))
                      rings)))))

;; The inverse: file text ⇒ alist ring -> entries (oldest first), every known
;; ring present. Unknown rings and malformed lines are ignored.
(define (savehist-parse text)
  (let ((acc (map (lambda (r) (cons r '())) *savehist-rings*)))
    (for-each
      (lambda (line)
        ;; Entries are escaped, so a record has exactly one raw tab.
        (let ((parts (split-many line "\t")))
          (when (and (= (length parts) 2) (not (starts-with? line "#")))
            (let ((ring (car parts))
                  (entry (session-unescape (cadr parts))))
              (when (and (alist-ref acc ring) (not (equal? entry "")))
                (set! acc (map (lambda (kv)
                                 (if (equal? (car kv) ring) (cons ring (cons entry (cdr kv))) kv))
                               acc)))))))
      (split-many text "\n"))
    (map (lambda (kv) (cons (car kv) (reverse (cdr kv)))) acc)))

;; Write the (freshly published) rings to disk.
(define (savehist-save)
  (when *savehist-enabled*
    (write-file (savehist-file)
                (savehist-serialize
                  (map (lambda (r) (cons r (session-ring r))) *savehist-rings*)))))

;; Restore every ring from disk (startup).
(define (savehist-load)
  (when (and *savehist-enabled* (file-exists? (savehist-file)))
    (for-each
      (lambda (kv)
        (when (and (not (null? (cdr kv)))
                   (or *savehist-kill-ring* (not (equal? (car kv) "kill"))))
          (set-session-ring! (car kv) (cdr kv))))
      (savehist-parse (read-file (savehist-file))))))

;; =============================================================================
;; desktop
;; =============================================================================

;; Explicit override from `(desktop-save-mode #t/#f)` (#f = unset, 'on / 'off).
;; When unset, follows the `restore-last-opened-files` option (default #f).
(define *desktop-save-override* #f)
(define *desktop-primary* #f)  ; this window owns the desktop (first in process)
(define *desktop-cleared* #f)  ; desktop-clear: stop writing until desktop-save
(define *desktop-restored* #f) ; #t once desktop-restore restored >= 1 buffer/terminal

(define (desktop-restored?) *desktop-restored*)

(define (desktop-file) (persistence-file "desktop"))
(define (desktop-save-mode on)
  (set! *desktop-save-override* (if on 'on 'off))
  (set-option "restore-last-opened-files" (if on #t #f)))

(define (desktop-save-enabled?)
  (cond
    ((equal? *desktop-save-override* 'on) #t)
    ((equal? *desktop-save-override* 'off) #f)
    (else (if (get-option "restore-last-opened-files") #t #f))))

(add-option-watcher "restore-last-opened-files"
  (lambda (val)
    (set! *desktop-save-override* #f)
    (when val (set! *desktop-cleared* #f))))

;; --- layout <-> lines (pure) ------------------------------------------------------
;; The split tree `(split vertical? ratio a b)` / `(leaf name path point selected?)`
;; (what `window-layout` returns) is written in preorder, one node per line:
;;   split<TAB>v|h<TAB>ratio
;;   leaf<TAB>point<TAB>1|0<TAB>name<TAB>path
(define (desktop-layout->lines tree)
  (if (equal? (car tree) 'split)
      (append (list (string-append "split\t" (if (nth tree 1) "v" "h")
                                   "\t" (number->string (nth tree 2))))
              (desktop-layout->lines (nth tree 3))
              (desktop-layout->lines (nth tree 4)))
      (list (string-append "leaf\t" (number->string (nth tree 3))
                           "\t" (if (nth tree 4) "1" "0")
                           "\t" (nth tree 1)
                           "\t" (nth tree 2)))))

;; Parse one node from the front of `lines` ⇒ (tree . remaining-lines), or #f.
(define (desktop-parse-node lines)
  (if (null? lines)
      #f
      (let ((parts (split-many (car lines) "\t")))
        (cond
          ((and (equal? (car parts) "leaf") (>= (length parts) 4))
           (cons (list 'leaf
                       (nth parts 3)
                       (if (>= (length parts) 5) (nth parts 4) "")
                       (or (string->number (nth parts 1)) 0)
                       (equal? (nth parts 2) "1"))
                 (cdr lines)))
          ((and (equal? (car parts) "split") (>= (length parts) 3))
           (let ((a (desktop-parse-node (cdr lines))))
             (and a
                  (let ((b (desktop-parse-node (cdr a))))
                    (and b
                         (cons (list 'split
                                     (equal? (nth parts 1) "v")
                                     (or (string->number (nth parts 2)) 0.5)
                                     (car a) (car b))
                               (cdr b)))))))
          (else #f)))))

(define (desktop-lines->layout lines)
  (let ((r (desktop-parse-node lines)))
    (if r (car r) #f)))

;; Drop leaves for which `keep?` is false (a buffer that can't be restored),
;; collapsing each split onto its surviving child. #f if nothing survives.
(define (desktop-prune-layout tree keep?)
  (cond
    ((not tree) #f)
    ((equal? (car tree) 'leaf) (if (keep? tree) tree #f))
    (else
     (let ((a (desktop-prune-layout (nth tree 3) keep?))
           (b (desktop-prune-layout (nth tree 4) keep?)))
       (cond ((and a b) (list 'split (nth tree 1) (nth tree 2) a b))
             (a a)
             (else b))))))

;; --- desktop file (pure) ----------------------------------------------------------
;;   # macros desktop v1
;;   perspective<TAB>root                 (optional)
;;   buffer<TAB>point<TAB>path            (one per file buffer, ring order, active last)
;;   terminal<TAB>1|0<TAB>name<TAB>cwd    (one per local terminal, ring order, active last; 1=auto-rename)
;;   split… / leaf…                       (single-tab-group layout, preorder; optional)
;;   tab-group<TAB>1|0                    (multi-tab-group blocks, each followed by split…/leaf…)
(define (desktop-serialize buffers layout perspective . rest)
  (let ((tab-groups (if (null? rest) '() (car rest)))
        (terminals (if (or (null? rest) (null? (cdr rest))) '() (cadr rest))))
    (join-lines
      (append
        (list "# macros desktop v1")
        (if perspective (list (string-append "perspective\t" perspective)) '())
        (map (lambda (b) (string-append "buffer\t" (number->string (cadr b)) "\t" (car b)))
             buffers)
        (map (lambda (t)
               (let ((auto? (if (>= (length t) 3) (nth t 2) #t)))
                 (string-append "terminal\t" (if auto? "1" "0")
                                "\t" (car t)
                                "\t" (cadr t))))
             terminals)
        (if (and (pair? tab-groups) (> (length tab-groups) 1))
            (let loop ((gs tab-groups) (acc '()))
              (if (null? gs)
                  acc
                  (let* ((g (car gs))
                         (active? (car g))
                         (tree (cadr g)))
                    (loop (cdr gs)
                          (append acc
                                  (cons (string-append "tab-group\t" (if active? "1" "0"))
                                        (desktop-layout->lines tree)))))))
            (if layout (desktop-layout->lines layout) '()))))))

;; Parse consecutive `tab-group<TAB>1|0` blocks from `lines` ⇒ ((active? tree) …).
(define (desktop-parse-tab-groups lines)
  (let loop ((rest lines) (acc '()))
    (if (null? rest)
        (reverse acc)
        (let ((parts (split-many (car rest) "\t")))
          (if (and (equal? (car parts) "tab-group") (>= (length parts) 2))
              (let ((active? (equal? (nth parts 1) "1"))
                    (parsed (desktop-parse-node (cdr rest))))
                (if parsed
                    (loop (cdr parsed) (cons (list active? (car parsed)) acc))
                    (reverse acc)))
              (loop (cdr rest) acc))))))

;; ⇒ (buffers layout perspective tab-groups terminals):
;; `buffers` is ((path point) …), `layout` is the active/single layout,
;; `tab-groups` is ((active? layout) …) or '(), and `terminals` is
;; ((name cwd auto-rename?) …).
(define (desktop-parse text)
  (let loop ((lines (split-many text "\n")) (buffers '()) (terminals '()) (persp #f))
    (if (null? lines)
        (list (reverse buffers) #f persp '() (reverse terminals))
        (let* ((line (car lines))
               (parts (split-many line "\t"))
               (head (car parts)))
          (cond
            ((equal? head "tab-group")
             (let* ((groups (desktop-parse-tab-groups lines))
                    (active (let find ((gs groups))
                              (cond ((null? gs) (if (null? groups) #f (cadr (car groups))))
                                    ((car (car gs)) (cadr (car gs)))
                                    (else (find (cdr gs)))))))
               (list (reverse buffers) active persp groups (reverse terminals))))
            ((or (equal? head "split") (equal? head "leaf"))
             (list (reverse buffers) (desktop-lines->layout lines) persp '() (reverse terminals)))
            ((and (equal? head "buffer") (>= (length parts) 3))
             (loop (cdr lines)
                   (cons (list (nth parts 2) (or (string->number (nth parts 1)) 0)) buffers)
                   terminals
                   persp))
            ((and (equal? head "terminal") (>= (length parts) 3))
             (loop (cdr lines)
                   buffers
                   (cons (list (nth parts 2)
                               (if (>= (length parts) 4) (nth parts 3) "")
                               (equal? (nth parts 1) "1"))
                         terminals)
                   persp))
            ((and (equal? head "perspective") (>= (length parts) 2))
             (loop (cdr lines) buffers terminals (nth parts 1)))
            (else (loop (cdr lines) buffers terminals persp)))))))

;; --- save / read ----------------------------------------------------------------

;; Write the (freshly published) desktop.
(define (desktop-write)
  (write-file (desktop-file)
              (desktop-serialize (session-file-buffers)
                                 (window-layout)
                                 (perspective-current)
                                 (tab-group-layouts)
                                 (session-terminal-buffers))))

;; Should the automatic paths (timer, quit) write the desktop?
(define (desktop-auto-save?)
  (and (desktop-save-enabled?) *desktop-primary* (not *desktop-cleared*)))

;; Restore a parsed desktop: files (missing ones skipped), local terminals in
;; their saved working directories, then the tab groups / pane tree pruned to
;; leaves showing a restorable file or terminal, then the current perspective.
(define (desktop-restore parsed)
  (let* ((buffers (filter (lambda (b) (file-exists? (car b))) (car parsed)))
         (terminals (if (>= (length parsed) 5) (nth parsed 4) '()))
         (terminal-names (map car terminals))
         (keep? (lambda (leaf)
                  (let ((name (nth leaf 1))
                        (path (nth leaf 2)))
                    (or (and (not (equal? path "")) (file-exists? path))
                        (and (equal? path "")
                             (not (equal? name ""))
                             (if (member name terminal-names) #t #f))))))
         (raw-groups (if (>= (length parsed) 4) (nth parsed 3) '()))
         (pruned-groups
           (let loop ((gs raw-groups) (acc '()))
             (if (null? gs)
                 (reverse acc)
                 (let ((p (desktop-prune-layout (cadr (car gs)) keep?)))
                   (loop (cdr gs)
                         (if p (cons (list (car (car gs)) p) acc) acc))))))
         (pruned (desktop-prune-layout (cadr parsed) keep?))
         ;; No restorable windows: still land on the last active file or terminal.
         (fallback (cond
                     ((not (null? buffers))
                      (let ((b (last buffers)))
                        (list 'leaf "" (car b) (cadr b) #t)))
                     ((not (null? terminals))
                      (let ((t (last terminals)))
                        (list 'leaf (car t) "" 0 #t)))
                     (else #f)))
         (restored-count (+ (length buffers) (length terminals))))
    (restore-file-buffers buffers)
    (when (not (null? terminals))
      (restore-terminal-buffers terminals))
    (cond
      ((>= (length pruned-groups) 2)
       (set-tab-group-layouts pruned-groups))
      ((= (length pruned-groups) 1)
       (set-window-layout (cadr (car pruned-groups))))
      ((or pruned fallback)
       (set-window-layout (or pruned fallback))))
    (when (> restored-count 0)
      (set! *desktop-restored* #t))
    (perspective-restore-current! (nth parsed 2))
    restored-count))

(define (desktop-read-file)
  (if (file-exists? (desktop-file))
      (desktop-restore (desktop-parse (read-file (desktop-file))))
      #f))

;; M-x desktop-save: write the desktop now (also re-arms saving after a clear).
(define (desktop--save-now)
  (desktop-write)
  (message (string-append "Desktop saved to " (desktop-file))))
(define-command (desktop-save)
  (set! *desktop-cleared* #f)
  (set! *desktop-primary* #t)
  (session-refresh 'desktop--save-now))

;; M-x desktop-read: restore the saved desktop into this session.
(define-command (desktop-read)
  (let ((n (desktop-read-file)))
    (set! *desktop-cleared* #f)
    (message (if n
                 (string-append "Desktop restored (" (number->string n) " buffer(s))")
                 "No saved desktop"))))

;; M-x desktop-clear: forget the saved desktop — delete the file and stop the
;; automatic saves (quit / timer) until the next desktop-save / desktop-read, so
;; the next launch starts clean. Open buffers are left alone.
(define-command (desktop-clear)
  (when (file-exists? (desktop-file)) (delete-file (desktop-file)))
  (set! *desktop-cleared* #t)
  (message "Desktop cleared — the next launch starts fresh"))

;; =============================================================================
;; lifecycle
;; =============================================================================

(define *session-autosave-ms* 300000)  ; 5 minutes
(define (session-set-autosave-interval ms) (set! *session-autosave-ms* ms))

;; Everything that writes on a fresh `session-refresh`.
(define (session-save-all)
  (savehist-save)
  (when (desktop-auto-save?) (desktop-write)))

(define (session-autosave-tick)
  (session-refresh 'session-save-all)
  (run-with-timer *session-autosave-ms* "session-autosave-tick"))

;; after-init-hook: restore, then start the autosave timer. Only the first window
;; of the process owns the desktop. A launch on explicit files doesn't take it
;; at all: it neither restores the saved desktop nor overwrites it on quit or
;; autosave (an explicit desktop-read / desktop-save still claims it).
;; The launch's explicit files. Tests override them through the setter, since
;; the real list comes from the process arguments. (The setter must live in
;; this file: Steel treats a global its own file never set!s as a constant, so
;; a set! from outside wouldn't reach session-launch-files.)
(define *session-launch-files-override* #f)
(define (session-set-launch-files! files) (set! *session-launch-files-override* files))
(define (session-launch-files) (or *session-launch-files-override* (command-line-files)))

(define (session-startup)
  (savehist-load)
  (set! *desktop-primary*
        (and (null? (session-launch-files))
             (not (multiplexer-attach-launch?))
             (session-claim-primary!)))
  (when (and (desktop-save-enabled?) *desktop-primary*)
    (desktop-read-file))
  (when (> *session-autosave-ms* 0)
    (run-with-timer *session-autosave-ms* "session-autosave-tick")))

;; kill-emacs-hook: the editor has just published fresh session state.
(define (session-kill-emacs) (session-save-all))

(add-hook "after-init-hook" 'session-startup)
(add-hook "kill-emacs-hook" 'session-kill-emacs)
