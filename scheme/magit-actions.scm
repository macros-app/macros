;; requires: core lib-async lib-section lib-transient magit-diff
;; Magit section targets, hunk staging, commit, branch, remotes, stash, log, and merge.

;; --- section at point -------------------------------------------------------

;; The (type path) of the file at point, or #f.
(define (magit-current)
  (let ((s (magit-section-at-line (buffer-line))))
    (if s (list (sec-type s) (sec-path s)) #f)))

;; The section type whose top-level header is exactly `line` ("untracked",
;; "unstaged", "staged"), or #f. Lets `s`/`u` act on a whole section from its
;; header line.
(define (magit-heading-type-at-line line)
  (let loop ((hs *magit-headings*))
    (cond ((null? hs) #f)
          ((= (car (car hs)) line) (cdr (car hs)))
          (else (loop (cdr hs))))))

;; Every file path in the sections of `type`, deduped (a partially-staged file
;; can list twice within a type otherwise).
(define (magit-files-of-type type)
  (dedup
    (map sec-path (filter (lambda (s) (equal? (sec-type s) type)) *magit-sections*))))

;; The hunk whose line range contains `line`, or #f.
;; hunk = (start end header hunk-text type path).
(define (magit-hunk-at-line line)
  (let loop ((hs *magit-hunks*))
    (cond ((null? hs) #f)
          ((let ((h (car hs))) (and (>= line (nth h 0)) (< line (nth h 1)))) (car hs))
          (else (loop (cdr hs))))))

;; The group (heading or body lines) containing `line`, or #f. Structural view
;; only — *magit-groups* is empty in the line view, so this is a no-op there.
(define (magit-group-at-line line)
  (let loop ((gs *magit-groups*))
    (cond ((null? gs) #f)
          ((let ((g (car gs)))
             (or (= (grp-heading g) line)
                 (and (>= line (grp-body-start g)) (< line (grp-body-end g)))))
           (car gs))
          (else (loop (cdr gs))))))
;; The group whose heading is exactly `line`, or #f — used by `s`/`u`/`k` to act
;; on a whole function when point sits on its sub-heading.
(define (magit-group-on-heading line)
  (let loop ((gs *magit-groups*))
    (cond ((null? gs) #f)
          ((= (grp-heading (car gs)) line) (car gs))
          (else (loop (cdr gs))))))
;; The hunks belonging to group `g`, in file order, as a single applyable patch
;; (file header + each hunk body). #f when the group is somehow empty.
(define (magit-group-hunks-of g)
  (reverse
    (filter (lambda (h) (and (>= (nth h 0) (grp-body-start g))
                             (< (nth h 0) (grp-body-end g))))
            *magit-hunks*)))
(define (magit-group-patch g)
  (let ((hs (magit-group-hunks-of g)))
    (if (null? hs)
        #f
        (string-append (nth (car hs) 2) "\n"
                       (string-join (map (lambda (h) (nth h 3)) hs) "\n") "\n"))))

;; --- target resolution for the point-based verbs -----------------------------
;; What `s` / `u` / `k` should act on when there is no region: the FIRST match
;; of hunk → function group (structural view, on its sub-heading) → top-level
;; section header → file, as a tagged list — ('hunk h), ('group g),
;; ('section type), ('file type path) — or #f. One resolver, one precedence:
;; a group sub-heading always wins over the header/file fallbacks (it is never
;; the same line as a top-level header, but a single order keeps the three
;; verbs from drifting apart again — discard used to check headers first).
(define (magit-target-at-point)
  (let* ((line (buffer-line))
         (h (magit-hunk-at-line line)))
    (if h
        (list 'hunk h)
        (let ((g (and (magit-structural?) (magit-group-on-heading line))))
          (if g
              (list 'group g)
              (let ((ht (magit-heading-type-at-line line)))
                (if ht
                    (list 'section ht)
                    (let ((cur (magit-current)))
                      (if cur (list 'file (car cur) (cadr cur)) #f)))))))))
(define (target-tag t) (car t))
(define (target-arg t) (nth t 1))

;; --- error surfacing --------------------------------------------------------
;; Run git, refresh, echo `msg` on success — or pop the stderr into a buffer.
(define (magit-do args msg)
  (let ((r (call-process-full "git" (append (list "-C" *magit-dir*) args) "")))
    (magit-refresh)
    (if (equal? (car r) "0") (message msg) (magit-error (nth r 2)))))
(define (magit-error stderr)
  (render-buffer "*magit-process*" "magit-log-mode"
                 (if (equal? (trim-end stderr) "") "git failed (no output)" (trim-end stderr)) '())
  (message "git failed — see *magit-process*"))

;; Lists from git, one item per non-empty line.
(define (magit-branches) (gix-branches *magit-dir*))
(define (magit-remotes)  (gix-remotes  *magit-dir*))
(define (magit-tags)     (gix-tags     *magit-dir*))

;; --- staging (hunk- and region-level) ---------------------------------------
;; Apply a patch to the index (or, for discard, the worktree). `--recount` lets
;; git fix the @@ counts so a hand-built (isolated or partial) hunk applies.
(define (magit-apply-patch-text patch to-index reverse?)
  (let* ((args (append (list "-C" *magit-dir* "apply" "--recount")
                       ;; 'both: index AND worktree (discarding a staged change)
                       (cond ((eq? to-index 'both) (list "--index"))
                             (to-index (list "--cached"))
                             (else '()))
                       (if reverse? (list "--reverse") '())
                       (list "-")))
         (r (call-process-full "git" args patch)))
    (magit-refresh)
    (if (equal? (car r) "0") #t (begin (magit-error (nth r 2)) #f))))
(define (magit-apply-hunk h to-index reverse?)
  (magit-apply-patch-text (string-append (nth h 2) "\n" (nth h 3) "\n") to-index reverse?))

;; --- partial (selected-region) hunk application -----------------------------
;; 0-based line index of byte `b` (newlines before it). O(b) but the status
;; buffer is small; avoids a dedicated primitive.
(define (magit-byte->line b)
  (- (length (split-many (buffer-substring 0 b) "\n")) 1))

;; Rebuild a hunk to contain ONLY the changed lines whose buffer line is within
;; [lo, hi], transforming the rest so the patch still applies. The transform
;; differs by direction; both keep context, keep selected +/- lines, and recast
;; the *unselected* changed lines into the form that makes the patch's matched
;; side equal the current index/worktree (git apply checks content; --recount
;; relaxes only the counts). Returns #f when no changed line is selected.
;; Forward (stage): unselected '+' dropped, unselected '-' becomes context.
(define (magit-xf-stage l sel?)
  (cond ((starts-with? l "+") (if sel? l #f))
        ((starts-with? l "-") (if sel? l (string-append " " (substring l 1 (string-length l)))))
        (else l)))
;; Reverse (unstage / discard): unselected '+' becomes context, '-' dropped.
(define (magit-xf-reverse l sel?)
  (cond ((starts-with? l "+") (if sel? l (string-append " " (substring l 1 (string-length l)))))
        ((starts-with? l "-") (if sel? l #f))
        (else l)))
;; Transform one hunk to its selected-region form, returning
;; (cons changed? "@@…\n<body>") — `changed?` is #t iff a +/- line was selected.
;; Several of these concatenate under one file header into a multi-hunk patch.
(define (magit-partial-hunk-text h lo hi xf)
  (let* ((hstart (nth h 0))
         (hlines (split-many (nth h 3) "\n"))
         (atat (car hlines))
         (body (cdr hlines)))
    (let loop ((bs body) (i 0) (out '()) (changed #f))
      (if (null? bs)
          (cons changed (string-append atat "\n" (string-join (reverse out) "\n")))
          (let* ((l (car bs))
                 (bl (+ hstart 1 i))
                 (sel? (and (>= bl lo) (<= bl hi)))
                 (xl (xf l sel?))
                 (change? (or (starts-with? l "+") (starts-with? l "-"))))
            (loop (cdr bs) (+ i 1)
                  (if xl (cons xl out) out)
                  (or changed (and sel? change?))))))))
;; A patch over `hunks` (all one file) keeping only those with a selected change.
;; #f when nothing in the region changed.
(define (magit-partial-multi hunks lo hi xf)
  (if (null? hunks)
      #f
      (let* ((header (nth (car hunks) 2))
             (kept (filter car (map (lambda (h) (magit-partial-hunk-text h lo hi xf)) hunks))))
        (if (null? kept)
            #f
            (string-append header "\n" (string-join (map cdr kept) "\n") "\n")))))

;; The selected buffer-line span [lo hi]; hi from re-1 so a selection ending at a
;; line boundary doesn't pull in the next line.
(define (magit-region-lines)
  (let ((rb (region-beginning)) (re (region-end)))
    (cons (magit-byte->line rb) (magit-byte->line (max rb (- re 1))))))
;; File-section paths of `type` whose heading line falls in [lo hi].
(define (magit-files-in lo hi type)
  (map sec-path (filter (lambda (s) (and (equal? (sec-type s) type)
                                         (>= (sec-heading s) lo) (<= (sec-heading s) hi)))
                        *magit-sections*)))
;; Hunks of `type` whose line range overlaps [lo hi], in file order.
(define (magit-hunks-in lo hi type)
  (reverse
   (filter (lambda (h) (and (equal? (nth h 4) type)
                            (<= (nth h 0) hi) (> (nth h 1) lo)))
           *magit-hunks*)))

;; A region selects a SET of things — whole files (when their headings are in the
;; region) and/or individual diff lines. Magit applies the op to all of them;
;; these handlers mirror that. A contiguous region can't span two files' diffs
;; without crossing the second file's heading, so the hunk path is single-file.

;; Stage every file in a working-tree section — `s` on the "Untracked files" or
;; "Unstaged changes" header. Both stage via `git add`.
(define (magit-stage-section type)
  (let ((files (magit-files-of-type type)))
    (if (null? files)
        (message "Nothing to stage in section")
        (magit-do (append (list "add" "--") (map magit-newpath files))
                  (string-append "Staged " (int->string (length files)) " file(s)")))))

;; Unstage every file in the "Staged changes" section — `u` on its header.
(define (magit-unstage-section)
  (let ((files (magit-files-of-type "staged")))
    (if (null? files)
        (message "Nothing to unstage in section")
        (magit-do (append (list "reset" "-q" "HEAD" "--")
                          (apply append (map magit-pathspecs files)))
                  (string-append "Unstaged " (int->string (length files)) " file(s)")))))

;; s: stage the region (multiple files and/or selected lines), else the section
;; on its header, else hunk/file at point.
(define (magit-stage)
  (if (region-active?)
      (let* ((r (magit-region-lines)) (lo (car r)) (hi (cdr r))
             (files (dedup (append (magit-files-in lo hi "untracked")
                                         (magit-files-in lo hi "unstaged")))))
        (if (not (null? files))
            (magit-do (append (list "add" "--") (map magit-newpath files))
                      (string-append "Staged " (int->string (length files)) " file(s)"))
            (let ((patch (magit-partial-multi (magit-hunks-in lo hi "unstaged") lo hi magit-xf-stage)))
              (if patch
                  (when (magit-apply-patch-text patch #t #f) (message "Staged region"))
                  (message "Nothing to stage in region")))))
      (let ((t (magit-target-at-point)))
        (cond
          ((not t) (message "Nothing to stage here"))
          ((eq? (target-tag t) 'hunk)
           (when (magit-apply-hunk (target-arg t) #t #f) (message "Staged hunk")))
          ((eq? (target-tag t) 'group)
           (let* ((g (target-arg t)) (patch (magit-group-patch g)))
             (when (and patch (magit-apply-patch-text patch #t #f))
               (message (string-append "Staged " (magit-group-display (grp-context g)))))))
          ((eq? (target-tag t) 'section)
           (if (member (target-arg t) (list "untracked" "unstaged"))
               (magit-stage-section (target-arg t))
               (message "Nothing to stage here")))
          ((equal? (nth t 1) "staged") (message "Already staged"))
          (else
           (magit-do (list "add" "--" (magit-newpath (nth t 2))) "Staged file"))))))

;; u: unstage the region (multiple files and/or selected lines), else hunk/file at point.
(define (magit-unstage)
  (if (region-active?)
      (let* ((r (magit-region-lines)) (lo (car r)) (hi (cdr r))
             (files (dedup (magit-files-in lo hi "staged"))))
        (if (not (null? files))
            (magit-do (append (list "reset" "-q" "HEAD" "--")
                              (apply append (map magit-pathspecs files)))
                      (string-append "Unstaged " (int->string (length files)) " file(s)"))
            (let ((patch (magit-partial-multi (magit-hunks-in lo hi "staged") lo hi magit-xf-reverse)))
              (if patch
                  (when (magit-apply-patch-text patch #t #t) (message "Unstaged region"))
                  (message "Nothing to unstage in region")))))
      (let ((t (magit-target-at-point)))
        (cond
          ((not t) (message "Nothing to unstage here"))
          ((eq? (target-tag t) 'hunk)
           (when (magit-apply-hunk (target-arg t) #t #t) (message "Unstaged hunk")))
          ((eq? (target-tag t) 'group)
           (let* ((g (target-arg t)) (patch (magit-group-patch g)))
             (when (and patch (magit-apply-patch-text patch #t #t))
               (message (string-append "Unstaged " (magit-group-display (grp-context g)))))))
          ((eq? (target-tag t) 'section)
           (if (equal? (target-arg t) "staged")
               (magit-unstage-section)
               (message "Nothing to unstage here")))
          ((not (equal? (nth t 1) "staged")) (message "Already unstaged"))
          (else
           (magit-do (append (list "reset" "-q" "HEAD" "--") (magit-pathspecs (nth t 2)))
                     "Unstaged file"))))))

(define (magit-stage-all)   (magit-do (list "add" "-A") "Staged all changes"))
(define (magit-unstage-all)
  (magit-confirm "Unstage all changes?"
    (lambda () (magit-do (list "reset" "-q" "HEAD") "Unstaged everything"))))

;; Discard every file in a whole section — `k`/`x` on its header. "untracked"
;; means `clean` the lot, "unstaged" means `checkout HEAD` the lot.
(define (magit-discard-section type)
  (let ((files (magit-files-of-type type)))
    (if (null? files)
        (message "Nothing to discard in section")
        (magit-confirm (string-append "Discard " (int->string (length files)) " file(s)?")
          (lambda ()
            (if (equal? type "untracked")
                (magit-discard-files files '())
                (magit-discard-files '() files)))))))

;; Discard one side wholesale: untracked files via `clean`, tracked via `checkout`.
;; Unstaged changes are restored from the INDEX (`checkout -- path`), so a file's
;; staged changes survive; `checkout HEAD --` would throw those away too.
(define (magit-discard-files untracked unstaged)
  (when (not (null? untracked))
    (magit-do (append (list "clean" "-f" "--") (map magit-newpath untracked))
              "Removed untracked file(s)"))
  (when (not (null? unstaged))
    (magit-do (append (list "checkout" "--") (apply append (map magit-pathspecs unstaged)))
              "Discarded file(s)")))

;; k: discard the region (multiple files and/or selected lines), else hunk/file
;; at point. Discarding is irreversible (working-tree loss), so it always confirms.
(define (magit-discard)
  (if (region-active?)
      (let* ((r (magit-region-lines)) (lo (car r)) (hi (cdr r))
             (untracked (dedup (magit-files-in lo hi "untracked")))
             (unstaged  (dedup (magit-files-in lo hi "unstaged"))))
        (if (or (not (null? untracked)) (not (null? unstaged)))
            (magit-confirm (string-append "Discard "
                             (int->string (+ (length untracked) (length unstaged))) " file(s)?")
              (lambda () (magit-discard-files untracked unstaged)))
            (let ((patch (magit-partial-multi (magit-hunks-in lo hi "unstaged") lo hi magit-xf-reverse)))
              (if (not patch)
                  (message "Nothing to discard in region")
                  (magit-confirm "Discard region?"
                    (lambda () (when (magit-apply-patch-text patch #f #t) (message "Discarded region"))))))))
      (let ((t (magit-target-at-point)))
        (cond
          ((not t) (message "Nothing to discard here"))
          ((eq? (target-tag t) 'hunk)
           (let ((h (target-arg t)))
             (magit-confirm "Discard hunk?"
               (lambda () (when (magit-apply-hunk h (if (equal? (nth h 4) "staged") 'both #f) #t)
                            (message "Discarded hunk"))))))
          ((eq? (target-tag t) 'group)
           (let* ((g (target-arg t)) (patch (magit-group-patch g)))
             (when patch
               (magit-confirm (string-append "Discard "
                                             (magit-group-display (grp-context g)) "?")
                 (lambda () (when (magit-apply-patch-text
                                    patch (if (equal? (grp-type g) "staged") 'both #f) #t)
                              (message "Discarded group")))))))
          ((eq? (target-tag t) 'section)
           (if (member (target-arg t) (list "untracked" "unstaged"))
               (magit-discard-section (target-arg t))
               (message "Nothing to discard here")))
          (else
           (let ((type (nth t 1)) (path (nth t 2)))
             (magit-confirm (string-append "Discard changes to " path "?")
               (lambda ()
                 (cond
                   ((equal? type "untracked")
                    (magit-do (list "clean" "-f" "--" (magit-newpath path))
                              (string-append "Removed " path)))
                   ;; Unstaged: back to the index, keeping what's staged.
                   ((equal? type "unstaged")
                    (magit-do (append (list "checkout" "--") (magit-pathspecs path))
                              (string-append "Discarded " path)))
                   (else
                    (magit-do (append (list "checkout" "HEAD" "--") (magit-pathspecs path))
                              (string-append "Discarded " path))))))))))))

;; --- commit (c): an editable *git-commit* buffer ----------------------------
;; Switch rows toggle commit flags; action rows read them. "Amend HEAD" reuses
;; the last message; --signoff / --no-verify reach the final `git commit`.
(define (magit-commit-toggle-amend)    (transient-toggle-arg "commit:amend" magit-commit-popup))
(define (magit-commit-toggle-signoff)  (transient-toggle-arg "commit:signoff" magit-commit-popup))
(define (magit-commit-toggle-noverify) (transient-toggle-arg "commit:noverify" magit-commit-popup))
(define (magit-commit-popup)
  (transient "Commit"
    (list
      (list "Switches"
            (list "a" (magit-sw-label "Amend HEAD"        "commit:amend")    'magit-commit-toggle-amend)
            (list "s" (magit-sw-label "Sign off (-s)"     "commit:signoff")  'magit-commit-toggle-signoff)
            (list "n" (magit-sw-label "No verify (-n)"    "commit:noverify") 'magit-commit-toggle-noverify))
      (list "Actions"
            (list "c" "Commit"             'magit-do-commit)
            (list "e" "Amend (no edit)"    'magit-do-amend)
            (list "w" "Reword last commit" 'magit-do-reword)))))
;; The extra `git commit` flags currently toggled on.
(define (magit-commit-flags)
  (magit-switch-args (list (cons "commit:signoff" "--signoff")
                           (cons "commit:noverify" "--no-verify"))))

;; Open the message buffer (empty for commit, last message for reword). `amend`
;; ("no" / "yes" / "reword") is stashed in a buffer-local so C-c C-c knows which
;; git command to run. A commit already being written is resumed, not appended
;; to (which duplicated the message and diff).
(define (magit-commit-buffer initial amend)
  (if (buffer-live? "*git-commit*")
      (begin (switch-to-buffer "*git-commit*")
             (message "Resuming the commit message in progress"))
      (magit-commit-buffer-new initial amend)))
(define (magit-commit-buffer-new initial amend)
  (append-to-buffer "*git-commit*" initial)
  ;; Show the staged diff (commented out) below the message, like `git commit`.
  (append-to-buffer "*git-commit*"
    (string-append "\n\n" magit-commit-comment-intro
                   (magit-comment-diff (gix-diff-cached *magit-dir*))))
  (set-major-mode "git-commit-mode")
  (buffer-local-set "magit-amend" amend)
  (goto-char 0) ; cursor at the top, ready to type the summary
  (message "Edit message — C-x k or C-c C-c to commit, C-c C-k to cancel"))
;; Save unsaved file buffers first, so the commit captures on-disk content the
;; user actually sees — magit's save-some-buffers-before-commit guard.
(define-command (magit-do-commit)
  (save-some-buffers)
  (if (transient-arg-active? "commit:amend")
      (magit-commit-buffer (gix-head-message *magit-dir*) "yes")
      (magit-commit-buffer "" "no")))
;; Reword edits only the message: `--only` keeps whatever is staged out of HEAD.
(define-command (magit-do-reword) (magit-commit-buffer (gix-head-message *magit-dir*) "reword"))
(define-command (magit-do-amend)
  (save-some-buffers)
  (magit-do (append (list "commit" "--amend" "--no-edit") (magit-commit-flags)) "Amended HEAD")
  (transient-clear-args "commit:"))

(define (magit-commit-confirm)
  (let* ((msg (magit-strip-comments (buffer-string)))
         (kind (buffer-local-get "magit-amend"))
         (amend (or (equal? kind "yes") (equal? kind "reword"))))
    (if (equal? msg "")
        (message "Aborting: empty commit message")
        ;; Resolve the real git dir: in a linked worktree or submodule `.git` is
        ;; a FILE (`gitdir: …`), so `<repo>/.git/…` can't be written.
        (let* ((gd (gix-git-dir *magit-dir*))
               (file (path-join (if (equal? gd "") (path-join *magit-dir* ".git") gd)
                                "MACROS_EDITMSG")))
          (write-file file msg)
          (let ((r (call-process-full "git"
                     (append (list "-C" *magit-dir* "commit")
                             (if amend (list "--amend") '())
                             (if (equal? kind "reword") (list "--only") '())
                             (magit-commit-flags)
                             (list "-F" file)) "")))
            ;; Keep the message buffer when the commit fails (a rejecting
            ;; hook, nothing staged): the typed message must not be lost.
            (if (equal? (car r) "0")
                (begin
                  (kill-buffer-named "*git-commit*")
                  (transient-clear-args "commit:")
                  (magit-render)
                  (message (if amend "Amended HEAD" "Committed")))
                (magit-error (nth r 2))))))))
(define (magit-commit-cancel)
  (kill-buffer-named "*git-commit*")
  (transient-clear-args "commit:")
  (magit-render)
  (message "Commit cancelled"))

;; Exiting the buffer (C-x k) finishes the commit, mirroring how a terminal
;; `git commit` commits when you save-and-close the editor: a non-empty message
;; commits, an empty one aborts (and closes the buffer either way).
(define (magit-commit-finish)
  (if (equal? (magit-strip-comments (buffer-string)) "")
      (magit-commit-cancel)
      (magit-commit-confirm)))
(define-key "git-commit-mode" "ctrl-c ctrl-c" 'magit-commit-confirm)
(define-key "git-commit-mode" "ctrl-c ctrl-k" 'magit-commit-cancel)
(define-key "git-commit-mode" "ctrl-x k"      'magit-commit-finish)

;; --- branch (b) -------------------------------------------------------------
(define (magit-branch-popup)
  (transient "Branch"
    (list (list "b" "Checkout"          'magit-checkout)
          (list "r" "Checkout remote"   'magit-checkout-remote)
          (list "c" "Create & checkout" 'magit-branch-create)
          (list "u" "Set upstream"      'magit-branch-set-upstream)
          (list "m" "Rename current"    'magit-branch-rename)
          (list "k" "Delete"            'magit-branch-delete))))
(define (magit-remote-branches) (gix-remote-branches *magit-dir*))
;; Check out a remote branch as a new local tracking branch ("origin/x" → "x").
(define-command (magit-checkout-remote)
  (helm (list (list "Checkout remote" (magit-remote-branches) 'magit-do-checkout-remote))))
(define (magit-do-checkout-remote rb)
  ;; Strip only the remote prefix: "origin/feature/login" → "feature/login".
  (let* ((parts (split-many rb "/"))
         (local (if (null? (cdr parts)) rb (string-join (cdr parts) "/"))))
    (magit-do (list "checkout" "-b" local "--track" rb) (string-append "Checked out " local))))
(define-command (magit-branch-set-upstream)
  (helm (list (list "Set upstream to" (magit-remote-branches) 'magit-do-set-upstream))))
(define (magit-do-set-upstream u) (magit-do (list "branch" "--set-upstream-to" u) (string-append "Upstream → " u)))
(define-command (magit-checkout)
  (helm (list (list "Checkout" (magit-branches) 'magit-do-checkout))))
(define (magit-do-checkout b) (magit-do (list "checkout" b) (string-append "Checked out " b)))
(define-command (magit-branch-create) (read-string "Create & checkout branch: " 'magit-do-branch-create))
(define (magit-do-branch-create name)
  (when (not (equal? (trim-end name) ""))
    (magit-do (list "checkout" "-b" name) (string-append "Created " name))))
(define-command (magit-branch-rename) (read-string "Rename current branch to: " 'magit-do-branch-rename))
(define (magit-do-branch-rename name)
  (when (not (equal? (trim-end name) ""))
    (magit-do (list "branch" "-m" name) (string-append "Renamed to " name))))
(define-command (magit-branch-delete)
  (helm (list (list "Delete branch" (magit-branches) 'magit-do-branch-delete))))
(define (magit-do-branch-delete b) (magit-do (list "branch" "-d" b) (string-append "Deleted " b)))

;; --- push / pull / fetch (P / F / f) ----------------------------------------
(define (magit-push-toggle-force)    (transient-toggle-arg "push:force" magit-push-popup))
(define (magit-push-toggle-noverify) (transient-toggle-arg "push:noverify" magit-push-popup))
(define (magit-push-flags)
  (magit-switch-args (list (cons "push:force" "--force-with-lease")
                           (cons "push:noverify" "--no-verify"))))
(define (magit-push-popup)
  (transient "Push"
    (list
      (list "Switches"
            (list "f" (magit-sw-label "Force with lease" "push:force")    'magit-push-toggle-force)
            (list "n" (magit-sw-label "No verify"        "push:noverify") 'magit-push-toggle-noverify))
      (list "Actions"
            (list "p" "Push"                'magit-push)
            (list "u" "Push & set upstream" 'magit-push-upstream)))))
;; The current branch's upstream from the porcelain header ("" when unset).
(define (magit-current-upstream)
  (nth (car (magit-porcelain-full)) 1))
;; Push the current branch. With no upstream configured a plain `git push`
;; aborts ("has no upstream branch"), so transparently fall back to `-u origin
;; HEAD` to create and track it on first push — git's push.autoSetupRemote.
(define-command (magit-push)
  (if (equal? (magit-current-upstream) "")
      (magit-run-async (append (list "push" "-u" "origin" "HEAD") (magit-push-flags))
                       "Pushed, upstream set")
      (magit-run-async (append (list "push") (magit-push-flags)) "Pushed"))
  (transient-clear-args "push:"))
(define-command (magit-push-upstream)
  (magit-run-async (append (list "push" "-u" "origin" "HEAD") (magit-push-flags)) "Pushed, upstream set")
  (transient-clear-args "push:"))

(define (magit-pull-toggle-rebase) (transient-toggle-arg "pull:rebase" magit-pull-popup))
(define (magit-pull-popup)
  (transient "Pull"
    (list
      (list "Switches"
            (list "r" (magit-sw-label "Rebase (--rebase)" "pull:rebase") 'magit-pull-toggle-rebase))
      (list "Actions"
            (list "p" "Pull" 'magit-pull)))))
(define-command (magit-pull)
  (magit-run-async (append (list "pull")
                           (magit-switch-args (list (cons "pull:rebase" "--rebase")))) "Pulled")
  (transient-clear-args "pull:"))

(define (magit-fetch-toggle-prune) (transient-toggle-arg "fetch:prune" magit-fetch-popup))
(define (magit-fetch-flags) (magit-switch-args (list (cons "fetch:prune" "--prune"))))
(define (magit-fetch-popup)
  (transient "Fetch"
    (list
      (list "Switches"
            (list "p" (magit-sw-label "Prune (--prune)" "fetch:prune") 'magit-fetch-toggle-prune))
      (list "Actions"
            (list "a" "Fetch all"    'magit-fetch-all)
            (list "o" "Fetch origin" 'magit-fetch-origin)))))
(define-command (magit-fetch-all)
  (magit-run-async (append (list "fetch" "--all") (magit-fetch-flags)) "Fetched all remotes")
  (transient-clear-args "fetch:"))
(define-command (magit-fetch-origin)
  (magit-run-async (append (list "fetch" "origin") (magit-fetch-flags)) "Fetched origin")
  (transient-clear-args "fetch:"))

;; --- stash (z) --------------------------------------------------------------
(define (magit-stash-popup)
  (transient "Stash"
    (list (list "z" "Stash"            'magit-stash)
          (list "m" "Stash w/ message" 'magit-stash-push-msg)
          (list "p" "Pop latest"       'magit-stash-pop)
          (list "shift-p" "Pop a stash…" 'magit-stash-pick)
          (list "a" "Apply latest"     'magit-stash-apply)
          (list "k" "Drop latest"      'magit-stash-drop)
          (list "shift-k" "Drop all"   'magit-stash-drop-all)
          (list "l" "List"             'magit-stash-list))))
(define-command (magit-stash-push-msg) (read-string "Stash message: " 'magit-do-stash-msg))
(define (magit-do-stash-msg m)
  (when (not (equal? (trim-end m) "")) (magit-do (list "stash" "push" "-m" m) "Stashed")))
;; "stash@{N}" names, newest first — the tag before the first ": " of each
;; gix-stash-list line (the `stash@{N}` tag itself never contains one).
(define (magit-stash-refs)
  (map (lambda (l) (car (split-many l ": "))) (gix-stash-list *magit-dir*)))
(define-command (magit-stash-pick)
  (helm (list (list "Pop stash" (magit-stash-refs) 'magit-do-stash-pop-ref))))
(define (magit-do-stash-pop-ref r) (magit-do (list "stash" "pop" r) (string-append "Popped " r)))
(define-command (magit-stash)       (magit-do (list "stash" "push") "Stashed"))
(define-command (magit-stash-pop)   (magit-do (list "stash" "pop") "Popped stash"))
(define-command (magit-stash-apply) (magit-do (list "stash" "apply") "Applied stash"))
(define-command (magit-stash-drop)
  (magit-confirm "Drop latest stash?"
    (lambda () (magit-do (list "stash" "drop") "Dropped stash"))))
(define-command (magit-stash-drop-all)
  (magit-confirm "Drop all stashes?"
    (lambda () (magit-do (list "stash" "clear") "Dropped all stashes"))))
(define-command (magit-stash-list)
  (magit-show-log "*magit-stash*" (string-join (gix-stash-list *magit-dir*) "\n")))

;; --- log (l) → a read-only *magit-log* buffer -------------------------------
(define (magit-log-toggle-graph) (transient-toggle-arg "log:graph" magit-log-popup))
(define-command (magit-log-popup)
  (if (not (magit-ensure-dir))  ; reachable via M-x from a file buffer
      (message "Not inside a git repository")
      (transient "Log"
        (list
          (list "Switches"
                (list "g" (magit-sw-label "Graph (--graph)" "log:graph") 'magit-log-toggle-graph))
          (list "Actions"
                (list "l" "Current branch" 'magit-log-current)
                (list "a" "All branches"   'magit-log-all)
                (list "f" "File at point"  'magit-log-file))))))
;; gix renders the oneline+decorate log (no subprocess); the `--graph` toggle
;; falls back to git, whose ASCII commit-graph art gix can't reproduce.
(define-command (magit-log-current)
  (magit-show-log "*magit-log*"
                  (if (transient-arg-active? "log:graph")
                      (git (append (list "log" "--oneline" "--decorate" "--graph")
                                   (list "-n" (int->string *magit-log-limit*))))
                      (string-join (gix-log-decorated *magit-dir* #f *magit-log-limit*) "\n"))))
(define-command (magit-log-all)
  (magit-show-log "*magit-log*"
                  (if (transient-arg-active? "log:graph")
                      (git (append (list "log" "--oneline" "--decorate" "--all" "--graph")
                                   (list "-n" (int->string *magit-log-limit*))))
                      (string-join (gix-log-decorated *magit-dir* #t *magit-log-limit*) "\n"))))
(define (magit-show-log name text)
  (render-buffer name "magit-log-mode"
                 (if (equal? (trim-end text) "") "No output." (trim-end text)) '()))
;; The short hash on the current log line, or "". The first whitespace-separated
;; token of length >= 7 — which skips any leading `--graph` glyphs (* | / \, all
;; single chars) and lands on the abbreviated hash.
(define (magit-log-hash)
  (let* ((b (line-bounds))
         (line (buffer-substring (car b) (cadr b)))
         (parts (filter (lambda (s) (>= (string-length s) 7)) (split-many line " "))))
    ;; A stash line's ref is "stash@{0}:" — drop the colon (`X:` names a tree).
    (if (null? parts) ""
        (let ((p (car parts)))
          (if (ends-with? p ":") (substring p 0 (- (string-length p) 1)) p)))))

;; RET in a log buffer: show the commit whose short hash starts the line, with
;; the same colorized diff as the status buffer (see magit-show-commit).
(define (magit-log-show)
  (let ((hash (magit-log-hash)))
    (when (not (equal? hash ""))
      (magit-show-commit hash))))

;; A (cherry-pick / revert) onto the commit at point in a log buffer.
(define (magit-log-cherry-pick)
  (let ((h (magit-log-hash)))
    (when (not (equal? h ""))
      (magit-do (list "cherry-pick" h) (string-append "Cherry-picked " h)))))
(define (magit-log-revert)
  (let ((h (magit-log-hash)))
    (when (not (equal? h ""))
      (magit-confirm (string-append "Revert " h "?")
        (lambda () (magit-do (list "revert" "--no-edit" h) (string-append "Reverted " h)))))))

;; Blame / log the file at point in the status buffer (read-only views).
;; gix blames the file when it matches HEAD; a modified file falls back to git,
;; which blames the working tree.
(define (magit-blame)
  (let ((cur (magit-current)))
    (if cur
        (let* ((path (magit-newpath (cadr cur)))
               (text (gix-blame-text *magit-dir* path)))
          (render-buffer "*magit-blame*" "magit-log-mode"
                         (if (equal? text "")
                             (git (list "blame" "--date=short" "--" path))
                             text)
                         '()))
        (message "No file at point"))))
(define (magit-log-file)
  (let ((cur (magit-current)))
    (if cur
        (magit-show-log "*magit-log*"
                        (string-join
                          (gix-log-file *magit-dir* (magit-newpath (cadr cur)) *magit-log-limit*) "\n"))
        (message "No file at point"))))

;; --- reset (X) --------------------------------------------------------------
(define (magit-reset-popup)
  (transient "Reset"
    (list (list "m" "Mixed — unstage, keep changes"   'magit-reset-mixed)
          (list "s" "Soft — undo last commit, keep"   'magit-reset-soft)
          (list "h" "Hard — DISCARD working changes"  'magit-reset-hard))))
(define-command (magit-reset-mixed) (magit-do (list "reset" "--mixed" "HEAD") "Reset (mixed)"))
(define-command (magit-reset-soft)  (magit-do (list "reset" "--soft" "HEAD~1") "Undid last commit (soft)"))
(define-command (magit-reset-hard)
  (magit-confirm "Hard reset to HEAD — discard ALL working changes?"
    (lambda () (magit-do (list "reset" "--hard" "HEAD") "Reset --hard HEAD"))))

;; --- remote (M) -------------------------------------------------------------
(define (magit-remote-popup)
  (transient "Remote"
    (list (list "a" "Add"    'magit-remote-add)
          (list "k" "Remove" 'magit-remote-remove))))
;; Two chained prompts; the name rides into the URL prompt's closure.
(define-command (magit-remote-add)
  (read-string "Remote name: "
    (lambda (name)
      (read-string "Remote URL: "
        (lambda (url) (magit-do (list "remote" "add" name url) "Remote added"))))))
(define-command (magit-remote-remove)
  (helm (list (list "Remove remote" (magit-remotes) 'magit-do-remote-remove))))
(define (magit-do-remote-remove r) (magit-do (list "remote" "remove" r) "Remote removed"))

;; --- tag (t) ----------------------------------------------------------------
(define (magit-tag-popup)
  (transient "Tag"
    (list (list "t" "Create" 'magit-tag-create)
          (list "k" "Delete" 'magit-tag-delete))))
(define-command (magit-tag-create) (read-string "Tag name: " 'magit-do-tag-create))
(define (magit-do-tag-create name)
  (when (not (equal? (trim-end name) ""))
    (magit-do (list "tag" name) (string-append "Tagged " name))))
(define-command (magit-tag-delete)
  (helm (list (list "Delete tag" (magit-tags) 'magit-do-tag-delete))))
(define (magit-do-tag-delete t) (magit-do (list "tag" "-d" t) (string-append "Deleted tag " t)))

;; --- merge (m) --------------------------------------------------------------
(define (magit-merge-popup)
  (transient "Merge"
    (list (list "m" "Merge branch"               'magit-merge)
          (list "o" "Take ours (file at point)"  'magit-take-ours)
          (list "t" "Take theirs (file at point)" 'magit-take-theirs)
          (list "a" "Abort"                      'magit-merge-abort))))
(define-command (magit-merge)
  (helm (list (list "Merge branch" (magit-branches) 'magit-do-merge))))
(define (magit-do-merge b) (magit-do (list "merge" b) (string-append "Merged " b)))
(define (magit-merge-abort) (magit-do (list "merge" "--abort") "Merge aborted"))

;; Whole-line face for a `git show` line. `in-diff` is #t once we've passed the
;; first "diff --git"; before that we're in the commit metadata/message, where
;; only Author/Date/Merge get a dim header tone (the subject/body stay default,
;; the hash is accented separately). In the diff body we reuse the status
;; buffer's added/removed/hunk/context faces.
(define (magit-show-commit-face l in-diff)
  (if (not in-diff)
      (cond ((starts-with? l "Author:") "magit-header")
            ((starts-with? l "Date:")   "magit-header")
            ((starts-with? l "Merge:")  "magit-header")
            ((starts-with? l "Commit:") "magit-header")
            (else #f))                                  ; "commit <hash>", subject, body
      (cond ((starts-with? l "diff --git") "magit-file")
            ((starts-with? l "index ")     "magit-context")
            ((starts-with? l "--- ")       "magit-context")
            ((starts-with? l "+++ ")       "magit-context")
            ((starts-with? l "old mode")   "magit-context")
            ((starts-with? l "new mode")   "magit-context")
            ((starts-with? l "new file")   "magit-context")
            ((starts-with? l "deleted file") "magit-context")
            ((starts-with? l "rename ")    "magit-context")
            ((starts-with? l "similarity") "magit-context")
            ((starts-with? l "@@")         "magit-hunk")
            ((starts-with? l "+")          "magit-added")
            ((starts-with? l "-")          "magit-removed")
            (else                          "magit-context"))))  ; context (leading space)

;; Render `git show <ref>` into *magit-commit* (magit-log-mode) with the same
;; colorization as the status diffs: green/red bodies, accented +/- markers, an
;; accented commit hash. Builds local accumulators (NOT the status buffer's
;; render globals) so returning to *magit* leaves its navigation state intact.
(define (magit-show-commit ref . rest)
  (let* ((dir   (if (null? rest) *magit-dir* (car rest)))
         (raw   (trim-end (gix-show dir ref)))
         (lines (split-many raw "\n")))
    (let loop ((ls lines) (n 0) (byte 0) (in-diff #f) (faces '()) (accents '()))
      (if (null? ls)
          (begin
            (render-buffer "*magit-commit*" "magit-log-mode" raw (reverse faces))
            (clear-overlays)
            (overlay-set-faces (reverse accents)))
          (let* ((l    (car ls))
                 (ind  (or in-diff (starts-with? l "diff --git")))
                 (face (magit-show-commit-face l ind))
                 (faces2 (if face (cons (list n face) faces) faces))
                 ;; Accent the hash on the "commit <hash>" metadata line.
                 (accents2
                  (if (starts-with? l "commit ")
                      (let ((hl (utf8-length
                                 (car (split-many (substring l 7 (string-length l)) " ")))))
                        (cons (list (+ byte 7) (+ byte 7 hl) "magit-hash") accents))
                      accents))
                 ;; Brighten the +/- marker on diff body lines (skip +++/--- headers).
                 (accents3
                  (cond ((not ind) accents2)
                        ((or (starts-with? l "+++ ") (starts-with? l "--- ")) accents2)
                        ((starts-with? l "+")
                         (cons (list byte (+ byte 1) "magit-add-marker") accents2))
                        ((starts-with? l "-")
                         (cons (list byte (+ byte 1) "magit-remove-marker") accents2))
                        (else accents2))))
            (loop (cdr ls) (+ n 1) (+ byte (utf8-length l) 1) ind faces2 accents3))))))

