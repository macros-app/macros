;; requires: core lib-async lib-section lib-transient magit-diff magit-actions
;; Magit dispatch menu, section cycling, inline blame, rebase, conflicts, and keymaps.

;; --- dispatch (?) : the top-level menu --------------------------------------
(define-command (magit-dispatch)
  (if (not (magit-ensure-dir))  ; reachable via M-x from a file buffer
      (message "Not inside a git repository")
      ;; Grouped (multi-column) transient: each inner list is a titled column.
      (transient "Magit"
        (list
          (list "Changes"
                (list "c"       "Commit" 'magit-commit-popup)
                (list "z"       "Stash"  'magit-stash-popup)
                (list "shift-x" "Reset"  'magit-reset-popup)
                (list "shift-h" "History" 'magit-toggle-history)
                (list "g"       "Refresh" 'magit-refresh))
          (list "Branch"
                (list "b"       "Branch" 'magit-branch-popup)
                (list "m"       "Merge"  'magit-merge-popup)
                (list "r"       "Rebase" 'magit-rebase-popup)
                (list "t"       "Tag"    'magit-tag-popup)
                (list "l"       "Log"    'magit-log-popup))
          (list "Remote"
                (list "shift-p" "Push"   'magit-push-popup)
                (list "shift-f" "Pull"   'magit-pull-popup)
                (list "f"       "Fetch"  'magit-fetch-popup)
                (list "shift-m" "Remote" 'magit-remote-popup))))))

;; --- TAB / RET (sections) ---------------------------------------------------
;; TAB: expand/collapse the section at point. Diff bodies render lazily — a
;; collapsed file emits no lines at all — so toggling a FILE section re-renders
;; the buffer (cheap: only expanded bodies are built). Toggling a function
;; group inside an expanded file keeps the in-place fold path: its lines
;; already exist, only their visibility changes.
(define (magit-toggle-fold)
  (let ((g (and (magit-structural?) (magit-group-at-line (buffer-line)))))
    (if g
        ;; Structural view, point in a function group → fold just that function.
        ;; `magit-apply-overlays` unfolds everything then re-folds, which churns
        ;; the scroll; pin the cursor's screen row so the buffer doesn't jump.
        (let ((row (window-cursor-row))
              (key (grp-key g)))
          (set! *magit-collapsed-groups*
                (if (member key *magit-collapsed-groups*)
                    (remove-equal key *magit-collapsed-groups*)
                    (cons key *magit-collapsed-groups*)))
          (magit-apply-overlays)
          (scroll-cursor-to-row row))
        ;; Otherwise (file heading, or line view) → toggle the file section and
        ;; re-render (magit-render restores point + pins the screen row itself).
        (let ((s (magit-section-at-line (buffer-line))))
          (when s
            (let ((key (sec-key s)))
              (set! *magit-expanded*
                    (if (member key *magit-expanded*)
                        (remove-equal key *magit-expanded*)
                        (cons key *magit-expanded*))))
            (magit-render))))))

;; The new-file starting line ("c" in "@@ -a,b +c,d @@") of a hunk header.
(define (magit-hunk-new-start header)
  (let loop ((parts (split-many header " ")))
    (cond ((null? parts) 1)
          ((starts-with? (car parts) "+")
           (or (string->number (car (split-many
                                      (substring (car parts) 1 (string-length (car parts))) ",")))
               1))
          (else (loop (cdr parts))))))

;; Work-tree line number for the diff line `line` inside hunk `h`: the hunk's
;; new-file start plus the count of context/added lines above `line` (removed
;; lines have no new-file counterpart, so they don't advance the count).
(define (magit-hunk-target-line h line)
  (let* ((idx    (- line (nth h 0)))            ; offset into the hunk (0 = @@)
         (hlines (split-many (nth h 3) "\n"))
         (c      (magit-hunk-new-start (car hlines))))
    (let loop ((i 1) (k 0))
      (if (or (>= i idx) (>= i (length hlines)))
          (+ c k)
          (let ((l (list-ref hlines i)))
            (loop (+ i 1)
                  (if (or (starts-with? l "+") (starts-with? l " ")) (+ k 1) k)))))))

;; RET: on a commit/stash line, show it; otherwise visit the file at point in
;; another panel (reusing a visible window showing that file, or an existing
;; sibling panel, and splitting right only when Magit is the sole window) —
;; landing on the exact line when point is inside a diff hunk.
(define (magit-visit-file)
  (let ((ref (magit-commit-at-line (buffer-line))))
    (if ref
        (magit-show-commit ref)
        (let ((s (magit-section-at-line (buffer-line))))
          (when s
            (let* ((h (magit-hunk-at-line (buffer-line)))
                   (target (if h (magit-hunk-target-line h (buffer-line)) 0))
                   (path (path-join *magit-dir* (magit-newpath (sec-path s))))
                   (live (find-buffer-visiting path))
                   (win (if (and live (not (equal? live "")))
                            (get-buffer-window live)
                            -1)))
              (cond
                ((>= win 0)
                 (select-window win))
                ((> (length (window-list)) 1)
                 (other-window)
                 (open-file path))
                (else
                 (split-window-right)
                 (other-window)
                 (open-file path)))
              ;; open-file is async: goto-line here would land in the old
              ;; buffer, so defer the jump until the file is current.
              (when (> target 0)
                (goto-when-visiting (if (and live (not (equal? live ""))) live "")
                                    path (- target 1) 0))))))))

;; --- inline blame (git-blame as virtual line suffixes) ----------------------
;; GitLens-style annotations on the END of each line, built on `set-line-suffix`.
;; Two modes share one parsed cache: full-file (`magit-blame-toggle`, every line)
;; and current-line (`magit-blame-line-toggle`, only point's line, follows the
;; cursor via post-command-hook). Each annotation shows short-hash, author, a
;; humanized date, and the commit summary, tinted by age.

;; Age-tinted faces for full-file mode: recent edits pop, ancient code recedes.
(set-face "magit-blame-recent" "#a6e22e")  ; < ~1 month
(set-face "magit-blame-mid"    "#b58900")  ; < ~1 year
(set-face "magit-blame-old"    "#6a6a6a")  ; older / dim
;; Current-line mode stays a quiet, uniform grey — it's a single annotation that
;; should sit behind the code, not a heat-map to scan.
(set-face "magit-blame-line"   "#5c5c5c")

;; `git blame --line-porcelain` repeats a full header block per line, so each
;; record is unambiguous: a 40-hex SHA header line, key/value lines, then the
;; source line (prefixed with a tab). Parse into `(final-line sha author epoch
;; summary)` records, in file order.
(define (magit-blame-hex40? line) (= (string-match "^[0-9a-f]{40} " line) 0))
(define (magit-blame-parse lines)
  (let loop ((ls lines) (sha "") (author "") (epoch 0) (summary "") (fline 0) (acc '()))
    (cond
      ((null? ls) (reverse acc))
      (else
        (let ((line (car ls)))
          (cond
            ;; The tab-prefixed content line ends the current record.
            ((and (> (string-length line) 0) (equal? (substring line 0 1) "\t"))
             (loop (cdr ls) "" "" 0 "" 0
                   (cons (list fline sha author epoch summary) acc)))
            ((starts-with? line "author ")
             (loop (cdr ls) sha (substring line 7 (string-length line)) epoch summary fline acc))
            ((starts-with? line "author-time ")
             (loop (cdr ls) sha author
                   (or (string->number (substring line 12 (string-length line))) 0)
                   summary fline acc))
            ((starts-with? line "summary ")
             (loop (cdr ls) sha author epoch (substring line 8 (string-length line)) fline acc))
            ((magit-blame-hex40? line)             ; "<sha> <orig> <final> [<n>]"
             (let ((toks (split-many line " ")))
               (loop (cdr ls) (list-ref toks 0) author epoch summary
                     (or (string->number (list-ref toks 2)) 0) acc)))
            (else (loop (cdr ls) sha author epoch summary fline acc))))))))

;; Age from the commit's author-time epoch — `current-time "%s"` is now in epoch
;; seconds, so no calendar arithmetic is needed.
(define (magit-blame-age-seconds epoch)
  (- (or (string->number (current-time "%s")) 0) epoch))
(define *magit-blame-day* 86400)
(define (magit-blame-humanize epoch)
  (let ((age (magit-blame-age-seconds epoch)) (day *magit-blame-day*))
    (cond ((< age 0) "in the future")
          ((< age day) "today")
          ((< age (* 2 day)) "yesterday")
          ((< age (* 7 day))   (string-append (number->string (quotient age day)) " days ago"))
          ((< age (* 30 day))  (string-append (number->string (quotient age (* 7 day))) " weeks ago"))
          ((< age (* 365 day)) (string-append (number->string (quotient age (* 30 day))) " months ago"))
          (else (string-append (number->string (quotient age (* 365 day))) " years ago")))))
(define (magit-blame-age-face epoch)
  (let ((age (magit-blame-age-seconds epoch)) (day *magit-blame-day*))
    (cond ((< age (* 30 day)) "magit-blame-recent")
          ((< age (* 365 day)) "magit-blame-mid")
          (else "magit-blame-old"))))

;; Record accessors + suffix rendering. rec = (final-line sha author epoch summary).
(define (magit-blame-rec-line rec) (list-ref rec 0))
(define (magit-blame-rec-sha rec)  (list-ref rec 1))
(define (magit-blame-uncommitted? rec)
  (let ((sha (magit-blame-rec-sha rec)))
    (equal? (substring sha 0 (min 8 (string-length sha))) "00000000")))
(define (magit-blame-trim s) (truncate-string s 50)) ; keep summaries from overflowing the line
(define (magit-blame-rec-suffix rec)
  (if (magit-blame-uncommitted? rec)
      "  Not committed yet"
      (string-append "  " (substring (magit-blame-rec-sha rec) 0 8)
                     "  " (list-ref rec 2)
                     ", " (magit-blame-humanize (list-ref rec 3))
                     " · " (magit-blame-trim (list-ref rec 4)))))
(define (magit-blame-rec-face rec)
  (if (magit-blame-uncommitted? rec) "magit-context" (magit-blame-age-face (list-ref rec 3))))

;; Parsed records for the current buffer, cached by line so current-line mode and
;; the at-point actions are O(1) per cursor move (no re-blame). Invalidated when
;; the active buffer changes.
(define *magit-blame-cache* (hash))
(define *magit-blame-buf* "")
;; gix-blame rows ("LINE\tSHA\tAUTHOR\tEPOCH\tSUMMARY") → the same
;; `(final-line sha author epoch summary)` records magit-blame-parse produces, so
;; all downstream rendering is shared.
(define (magit-blame-gix-records dir file)
  (map (lambda (row)
         (let ((f (split-many row "\t")))
           (list (or (string->number (list-ref f 0)) 0)   ; final line
                 (list-ref f 1)                            ; sha
                 (list-ref f 2)                            ; author
                 (or (string->number (list-ref f 3)) 0)   ; author-time epoch
                 (list-ref f 4))))                         ; summary
       (gix-blame dir file)))
;; Prefer gix (no subprocess). It returns rows only when the file matches HEAD
;; byte-for-byte, so a non-empty result is guaranteed to line up. For a modified
;; file gix yields nothing and we fall back to `git blame --line-porcelain`,
;; which blames the working tree and flags uncommitted lines.
(define (magit-blame-fetch dir file)
  (let ((recs (magit-blame-gix-records dir file)))
    (if (null? recs)
        (magit-blame-parse
          (split-many (call-process "git" (list "-C" dir "blame" "--line-porcelain" "--" file)) "\n"))
        recs)))
(define (magit-blame-store file recs)
  (set! *magit-blame-buf* file)
  (set! *magit-blame-cache* (hash))
  (for-each (lambda (rec)
              (set! *magit-blame-cache*
                    (hash-insert *magit-blame-cache* (magit-blame-rec-line rec) rec)))
            recs))
;; The file to blame: the buffer's real path — its name may be uniquified
;; (`mod.rs<parser>`), which git can't resolve. Falls back to the name.
(define (magit-blame-file) (buffer-path-or-name))
(define (magit-blame-ensure)
  (when (not (equal? (magit-blame-file) *magit-blame-buf*))
    (magit-blame-store (magit-blame-file) (magit-blame-fetch (buffer-directory) (magit-blame-file))))
  *magit-blame-cache*)
(define (magit-blame-rec-at line)     ; line is 1-based (git's final line)
  (hash-try-get (magit-blame-ensure) line))

;; --- full-file mode ---------------------------------------------------------
;; Annotate only the FIRST line of each run of consecutive lines from the same
;; commit, so a block authored in one commit reads cleanly instead of repeating
;; the same hash/date on every line.
(define *magit-blame-on* #f)
(define (magit-blame-annotate)
  (let* ((dir (buffer-directory)) (file (magit-blame-file))
         (recs (magit-blame-fetch dir file)))
    (if (null? recs)
        (message "git blame: nothing to annotate")
        (begin
          (magit-blame-store file recs)
          (let loop ((rs recs) (prev ""))
            (when (not (null? rs))
              (let* ((rec (car rs)) (sha (magit-blame-rec-sha rec)))
                (when (not (equal? sha prev))
                  (set-line-suffix (- (magit-blame-rec-line rec) 1)
                                   (magit-blame-rec-suffix rec) (magit-blame-rec-face rec)))
                (loop (cdr rs) sha))))
          (set! *magit-blame-on* #t)
          (message "Blame on — C-x v b toggles off")))))

;; --- current-line mode (off by default) -------------------------------------
;; Show blame only on point's line, re-placing it as the cursor moves. Driven by
;; `post-command-hook`, which fires (once per cursor-line change) only while the
;; hook is registered — so there's zero cost unless this mode is on.
(define *magit-blame-line-on* #f)
(define *magit-blame-line-last* #f)          ; (buffer-name . 1-based-line)
(define (magit-blame-line-refresh)
  ;; Skip fileless/special buffers (`*magit*`, `*Help*`, scratch): they visit no
  ;; file, so blaming them just spawns a failing git on every cursor move.
  (when (and *magit-blame-line-on* (not (equal? (buffer-file-name) "")))
    (let* ((ln (+ (buffer-line) 1))          ; buffer-line is 0-based; cache is 1-based
           (key (cons (current-buffer) ln)))
      (when (not (equal? key *magit-blame-line-last*))
        (set! *magit-blame-line-last* key)
        (clear-line-suffixes)
        (let ((rec (magit-blame-rec-at ln)))
          (when rec
            (set-line-suffix (- ln 1) (magit-blame-rec-suffix rec) "magit-blame-line")))))))

(define (magit-blame--invalidate-on-save)
  (when (equal? (magit-blame-file) *magit-blame-buf*)
    (set! *magit-blame-buf* "")
    (set! *magit-blame-cache* (hash))
    (set! *magit-blame-line-last* #f)))
(add-hook "after-save-hook" "magit-blame--invalidate-on-save")

;; --- shared teardown + toggles ----------------------------------------------
(define (magit-blame-off)
  (clear-line-suffixes)
  (set! *magit-blame-on* #f)
  (when *magit-blame-line-on*
    (set! *magit-blame-line-on* #f)
    (set! *magit-blame-line-last* #f)
    (remove-hook "post-command-hook" "magit-blame-line-refresh")))
(define-command (magit-blame-toggle)
  (if *magit-blame-on*
      (begin (magit-blame-off) (message "Blame off"))
      (begin (magit-blame-off) (magit-blame-annotate))))
(define-command (magit-blame-line-toggle)
  (if *magit-blame-line-on*
      (begin (magit-blame-off) (message "Blame (current line) off"))
      (begin
        (magit-blame-off)                    ; full-file and line modes are exclusive
        (set! *magit-blame-line-on* #t)
        (add-hook "post-command-hook" "magit-blame-line-refresh")
        (magit-blame-line-refresh)
        (message "Blame (current line) on — follows point"))))

;; --- at-point actions (work in either mode) ---------------------------------
(define-command (magit-blame-show)              ; show the commit that last touched this line
  (let ((rec (magit-blame-rec-at (+ (buffer-line) 1))))
    (cond ((not rec) (message "No blame for this line"))
          ((magit-blame-uncommitted? rec) (message "Line not committed yet"))
          (else
           ;; `*magit-dir*` is only set once magit-status has opened, and inline
           ;; blame can run with no status buffer — so pass THIS buffer's repo
           ;; explicitly (a status buffer for another repo keeps its directory).
           (magit-show-commit (magit-blame-rec-sha rec) (buffer-directory))))))
(define-command (magit-blame-copy)              ; copy the commit hash to the clipboard
  (let ((rec (magit-blame-rec-at (+ (buffer-line) 1))))
    (cond ((not rec) (message "No blame for this line"))
          ((magit-blame-uncommitted? rec) (message "Line not committed yet"))
          (else (let ((sha (magit-blame-rec-sha rec)))
                  (clipboard-set sha)
                  (message (string-append "Copied " (substring sha 0 8))))))))

;; --- section navigation + visibility cycling --------------------------------
;; Navigation targets: every file-section heading + every commit/stash line.
(define (magit-nav-lines)
  (append (map sec-heading *magit-sections*)
          ;; In the structural view, function sub-headings are nav stops too, so
          ;; M-n / M-p step function by function within a file.
          (if (magit-structural?) (map grp-heading *magit-groups*) '())
          (map car *magit-commit-lines*)))
(define (magit-next-section)
  (let loop ((hs (magit-nav-lines)) (cur (buffer-line)) (best #f))
    (cond ((null? hs) (when best (goto-line best)))
          ((and (> (car hs) cur) (or (not best) (< (car hs) best)))
           (loop (cdr hs) cur (car hs)))
          (else (loop (cdr hs) cur best)))))
(define (magit-prev-section)
  (let loop ((hs (magit-nav-lines)) (cur (buffer-line)) (best #f))
    (cond ((null? hs) (when best (goto-line best)))
          ((and (< (car hs) cur) (or (not best) (> (car hs) best)))
           (loop (cdr hs) cur (car hs)))
          (else (loop (cdr hs) cur best)))))
;; S-TAB: collapse-all when anything is expanded, else expand-all (magit cycle).
;; Bodies render lazily, so both directions rebuild the buffer text.
(define (magit-cycle-all)
  (set! *magit-expanded*
        (if (null? *magit-expanded*) (map sec-key *magit-sections*) '()))
  (magit-render))

;; v: switch between the line view and the structural (group-by-function) view.
;; A full re-render is needed — the two lay the diff out differently.
(define-command (magit-toggle-view)
  (set! *magit-diff-view* (if (magit-structural?) "line" "structural"))
  (magit-refresh)
  (message (if (magit-structural?) "Structural diff view" "Line diff view")))

;; --- process buffer ($) + opportunistic refresh -----------------------------
(define (magit-process-buffer)
  (if (buffer-live? "*magit-process*")
      (switch-to-buffer "*magit-process*")
      (render-buffer "*magit-process*" "magit-log-mode" "(no git process output yet)" '())))
;; Refresh the status whenever *magit* is open — including while you're editing
;; and saving a file in another window. The render is quiet (no focus steal, in
;; place) since the save happens from a different buffer. Cheap now that the
;; whole render is gix-backed (no subprocess per refresh).
(define (magit-maybe-refresh)
  (when (buffer-live? "*magit*")
    (set! *magit-quiet* #t)
    (magit-render)
    (set! *magit-quiet* #f)))
(add-hook "after-save-hook" "magit-maybe-refresh")

;; Git-gutter (diff-hl): recompute the active buffer's working-tree-vs-HEAD
;; change bars when it's saved or first opened. Both hooks run with no args, so
;; the nullary `magit-gutter-refresh` command can be registered directly. The
;; Rust side no-ops cheaply when the gutter is off or the buffer has no file, so
;; this is safe to fire on every save. For a live, edit-by-edit gutter, also add
;; it to a more frequent hook in init.scm, e.g.
;;   (add-hook "post-command-hook" "magit-gutter-refresh")
(add-hook "after-save-hook" "magit-gutter-refresh")
(add-hook "find-file-hook" "magit-gutter-refresh")

;; Live refresh from the repo watch (watch-tree in magit-render). Fires once per
;; debounced change batch with the watched repo root. Render fully (overlays) when
;; *magit* is in front, quietly (in place, no overlays) when it's in a background
;; window — overlays target the active buffer, so a background refresh must skip
;; them. Only reacts to our own repo (the hook also fires for dired/dired-sidebar).
(define (magit-on-fs-change dir)
  (when (and (buffer-live? "*magit*")
             (equal? (strip-trailing-slash dir) (strip-trailing-slash *magit-dir*)))
    (if (equal? (current-buffer) "*magit*")
        (magit-render)
        (begin (set! *magit-quiet* #t) (magit-render) (set! *magit-quiet* #f)))))
(add-hook "directory-changed-hook" "magit-on-fs-change")

;; Stop watching the repo when the status buffer is closed. If `magit-open`
;; created a split panel for `*magit*` (and another panel remains in this tab
;; group), close that panel as well so the layout returns to how it was before.
(define (magit-quit)
  (let ((close-win (and (magit-created-window?) (> (length (window-list)) 1))))
    (set-magit-created-window! #f)
    (watch-tree "magit" '())
    (if close-win
        (kill-buffer-and-window)
        (kill-buffer))))

;; --- copy (y) + gitignore (i) -----------------------------------------------
(define (magit-copy)
  (let ((ref (magit-commit-at-line (buffer-line))))
    (if ref
        (begin (clipboard-set ref) (message (string-append "Copied " ref)))
        (let ((cur (magit-current)))
          (if cur
              (let ((p (magit-newpath (cadr cur))))
                (clipboard-set p) (message (string-append "Copied " p)))
              (message "Nothing to copy here"))))))
(define (magit-gitignore)
  (let ((cur (magit-current)))
    (if (not cur)
        (message "No file at point")
        (let* ((path (magit-newpath (cadr cur)))
               (gi (path-join *magit-dir* ".gitignore"))
               (existing (read-file-strict gi))
               (sep (if (or (equal? existing "") (ends-with? existing "\n")) "" "\n")))
          (write-file gi (string-append existing sep path "\n"))
          (magit-refresh)
          (message (string-append "Added " path " to .gitignore"))))))

;; --- rebase (r) -------------------------------------------------------------
;; Non-interactive rebase + the in-progress controls. (Interactive todo editing
;; — squash/fixup/reorder — needs a sequence-editor callback the process layer
;; doesn't expose yet, so it's intentionally omitted.)
(define (magit-rebase-popup)
  (transient "Rebase"
    (list (list "e" "Rebase onto…" 'magit-rebase-onto)
          (list "c" "Continue"     'magit-rebase-continue)
          (list "s" "Skip"         'magit-rebase-skip)
          (list "a" "Abort"        'magit-rebase-abort))))
(define-command (magit-rebase-onto)
  (helm (list (list "Rebase onto" (magit-branches) 'magit-do-rebase-onto))))
(define (magit-do-rebase-onto b) (magit-do (list "rebase" b) (string-append "Rebased onto " b)))
(define-command (magit-rebase-continue) (magit-do (list "rebase" "--continue") "Rebase continued"))
(define-command (magit-rebase-skip)     (magit-do (list "rebase" "--skip") "Skipped commit"))
(define-command (magit-rebase-abort)
  (magit-confirm "Abort rebase?" (lambda () (magit-do (list "rebase" "--abort") "Rebase aborted"))))

;; --- merge-conflict resolution ----------------------------------------------
;; Conflicted files show with an "unmerged" label in the working tree. Take one
;; side wholesale, then stage (`s`) to mark resolved.
(define (magit-take-ours)
  (let ((cur (magit-current)))
    (if cur
        (magit-do (list "checkout" "--ours" "--" (magit-newpath (cadr cur))) "Took ours — stage to resolve")
        (message "No file at point"))))
(define (magit-take-theirs)
  (let ((cur (magit-current)))
    (if cur
        (magit-do (list "checkout" "--theirs" "--" (magit-newpath (cadr cur))) "Took theirs — stage to resolve")
        (message "No file at point"))))

;; The status / log porcelain are read-only views, not code — no line numbers.
;; (The commit-message buffer, git-commit-mode, keeps them: it's editable text.)
(set-option "line-numbers:magit-status" "false")
(set-option "line-numbers:magit-log-mode" "false")
;; Highlight the line at point (hl-line) — these are navigational list buffers
;; where "what's under the cursor" drives every single-key action.
(set-option "hl-line:magit-status" "true")
(set-option "hl-line:magit-log-mode" "true")

;; --- keymaps ----------------------------------------------------------------
;; magit-status (matches magit's keys; uppercase = shift-, shown prettified in
;; transient menus via Rust pretty_key).
(define-keys "magit-status"
  '(("s" magit-stage)
    ("shift-s" magit-stage-all)
    ("u" magit-unstage)
    ("shift-u" magit-unstage-all)
    ("k" magit-discard)
    ("c" magit-commit-popup)
    ("b" magit-branch-popup)
    ("shift-p" magit-push-popup)
    ("shift-f" magit-pull-popup)
    ("f" magit-fetch-popup)
    ("z" magit-stash-popup)
    ("l" magit-log-popup)
    ("shift-x" magit-reset-popup)
    ("shift-m" magit-remote-popup)
    ("t" magit-tag-popup)
    ("m" magit-merge-popup)
    ("shift-b" magit-blame)
    ("r" magit-rebase-popup)
    ("y" magit-copy)
    ("i" magit-gitignore)
    ("$" magit-process-buffer)
    ("shift-h" magit-toggle-history)
    ("?" magit-dispatch)
    ("g" magit-refresh)
    ("v" magit-toggle-view)
    ("n" next-line)
    ("p" previous-line)
    ("alt-n" magit-next-section)
    ("alt-p" magit-prev-section)
    ("q" magit-quit)
    ("tab" magit-toggle-fold)
    ("backtab" magit-cycle-all)
    ("shift-tab" magit-cycle-all)
    ("enter" magit-visit-file)
    ;; Shadows fundamental's C-g inside magit so it can cancel a live push/pull.
    ("ctrl-g" magit-keyboard-quit)))

;; Evil + Helix overlays (each consulted only under its own modal mode, before
;; the keymap above, so the Emacs defaults are untouched). The collection layer
;; gives every special buffer `j`/`k` motion, which takes `k` over from discard
;; — so re-expose discard on `x` (free in magit; `X`/shift-x is reset). `g g`
;; makes `g` a prefix, shadowing the single-`g` refresh, so re-expose refresh on
;; `g r`, matching evil-collection's magit bindings. Magit's modal keymap
;; doesn't bind `0` / `^` (only `$`, which stays `magit-process-buffer`), so
;; expose the vim line-start motions too. The motion helpers are evil.scm's
;; (plain point moves, modal-agnostic); everything else — s/u/c/b/P/F/z/l/… —
;; stays as magit bound it.
(for-each
 (lambda (prefix)
   (let ((km (string-append prefix "magit-status")))
     (define-keys km
       '(("x" magit-discard)
         ("g g" evil-goto-first-line)
         ("shift-g" evil-goto-last-line)
         ("g r" magit-refresh)
         ("0" move-beginning-of-line)
         ("^" evil-first-non-blank)
         ;; Escape = the modal C-g: cancels a live push/pull like C-g does.
         ("escape" magit-keyboard-quit)))))
 (list "evil-normal:" "helix-normal:"))
;; Helix goes to the bottom with `g e`, not `G` (which is vim's). Both are bound
;; under Helix so either muscle memory works, matching dired-sidebar.
(define-key "helix-normal:magit-status" "g e" 'evil-goto-last-line)

;; Log / commit / stash-list buffers.
(define-list-mode-keys "magit-log-mode" 'magit-log-show)
(define-key "magit-log-mode" "shift-a" 'magit-log-cherry-pick)
(define-key "magit-log-mode" "v" 'magit-log-revert)

;; Launch with C-x g (resolves the repo from the current buffer's directory).
(define-key "fundamental" "ctrl-x g" 'magit-status)

;; C-x M: pick a different repo via Helm, then open magit there (e.g. from
;; *scratch*, or to jump to another project).
(define-command (helm-magit)
  (helm (list (list "Open git repo in" "find-file-candidates" 'magit-status-in))))
(define-key "fundamental" "ctrl-x shift-m" 'helm-magit)

;; C-x v …: inline git-blame controls on the current file buffer (Emacs vc-prefix).
(define-keys "fundamental"
  '(("ctrl-x v b" magit-blame-toggle)             ; full-file blame
    ("ctrl-x v shift-b" magit-blame-line-toggle)  ; current-line blame
    ("ctrl-x v enter" magit-blame-show)           ; show commit at point
    ("ctrl-x v y" magit-blame-copy)))             ; copy hash at point

;; `magit` is the familiar alias for `magit-status`.
(define-command (magit) (magit-status))

;; M-x exposure: the entry points and standalone git operations above are all
;; `define-command`s, so they register as they're defined. Deliberately NOT
;; registered: the section / file-at-point operations (stage, unstage, discard,
;; blame-file, log-file, take-ours/theirs), which only make sense with point
;; inside a magit buffer, and the *-popup / accessor helpers.
