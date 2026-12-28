;; requires: core lib-async lib-section lib-transient

;; Magit — a git porcelain, built entirely in Scheme on the special-buffer and
;; transient primitives (the Rust side knows nothing about git):
;;   * `call-process`  — run git, get stdout
;;   * `render-buffer` — draw a read-only buffer with per-line faces
;;   * `buffer-line` / `goto-line` — find / restore the section at point
;;   * `transient`     — the commit popup
;;
;; This mirrors how `magit-section` + `transient` sit on top of plain Emacs
;; primitives. Folding-by-regeneration: a refresh just rebuilds the buffer text.

;; Faces (fall back to the default fg if a theme doesn't define them). Every
;; "magit-*" face below is user-overridable: redefine any of them in init.scm
;; with (set-face "<name>" "#rrggbb") — init.scm loads after this file, so your
;; color wins (themes can set them too, via load-theme).
(set-face "magit-section-heading" "#a6e22e")
(set-face "magit-file" "#e6db74")
(set-face "magit-key" "#66d9ef")
;; Diff faces: whole-line colors (via render-buffer line faces).
(set-face "magit-added" "#7a9a3a")    ; dim green body for +lines
(set-face "magit-removed" "#b34a5f")  ; dim red body for -lines
(set-face "magit-hunk" "#66d9ef")     ; @@ hunk headers
(set-face "magit-context" "#888888")  ; unchanged context lines
;; Structural-view sub-heading: the enclosing function/scope a run of hunks
;; lives in (git's `@@ … @@ <context>` funcname). Dim teal so it reads as a
;; child of the yellow file name without competing with the green section title.
(set-face "magit-group" "#7fb0a8")
;; Sub-line overlay accents: the leading +/- marker, brighter than its line.
(set-face "magit-add-marker" "#a6e22e")
(set-face "magit-remove-marker" "#f92672")
;; Within-line word diff (delta / diff-highlight style). A MODIFIED line reads in
;; three tiers: a dim base for the unchanged text, the bright marker, and the
;; bright changed span. (A fully added/removed line — no pairing — keeps the
;; medium body face above instead, so brand-new lines still read clearly.)
(set-face "magit-added-dim" "#4e5e34")    ; unchanged text on a modified +line
(set-face "magit-removed-dim" "#6e4651")  ; unchanged text on a modified -line
(set-face "magit-word-added" "#cdee69")   ; the changed span on a +line
(set-face "magit-word-removed" "#fc6a8a") ; the changed span on a -line
;; File-status labels in front of changed files (Emacs magit's "modified",
;; "new file", "deleted", …). Each label is overlay-colored by its status.
(set-face "magit-label-modified" "#e2c08d")
(set-face "magit-label-new"      "#a6e22e")
(set-face "magit-label-deleted"  "#f92672")
(set-face "magit-label-renamed"  "#66d9ef")
(set-face "magit-label-other"    "#e6db74")
;; Commit short hashes in log / unpushed / recent-commits sections.
(set-face "magit-hash" "#b58900")
;; Header lines: the "Head:" / "Merge:" label column vs the branch name vs the
;; trailing subject/tracking info — three tiers so they read apart.
(set-face "magit-header" "#9a9a9a")  ; the label column
(set-face "magit-branch" "#66d9ef")  ; branch / upstream names
;; Current-line band (hl-line, painted by the Rust element as a background).
;; Translucent white reads well on any dark theme.
(set-face "hl-line" "#ffffff14")
;; Git-gutter (diff-hl): per-line change bars in the line-number gutter of
;; ordinary file buffers — added (green bar), modified (amber bar), removed
;; (red mark where lines were deleted). These mark the working tree against
;; HEAD, the inverse of the magit-status diff faces above. Configure with
;;   (set-option "magit-gutter" #f)          ; disable entirely
;;   (set-option "magit-gutter-width" 3)     ; bar width in px (1–8, default 2)
;;   (set-option "magit-gutter-deleted" #f)  ; hide deletion marks
;; or toggle live with M-x magit-gutter-mode; M-x magit-gutter-refresh recomputes.
(set-face "magit-gutter-added" "#6cae3e")
(set-face "magit-gutter-modified" "#c7a23a")
(set-face "magit-gutter-removed" "#c1574b")

;; --- git plumbing -----------------------------------------------------------

;; History depth caps: how many commits the log views fetch, and how many the
;; unpushed/unpulled sections walk before cutting off.
(define *magit-log-limit* 200)
(define *magit-unpushed-limit* 256)

;; The repo root magit is operating on. Resolved from the buffer you launch from
;; (NOT the process cwd) — like Emacs's `magit-toplevel` over `default-directory`.
(define *magit-dir* ".")

;; Run git in the status buffer's repo, returning stdout.
(define (git args)
  (call-process "git" (append (list "-C" *magit-dir*) args)))

;; Walk up from `dir` to the enclosing git work tree, like `magit-toplevel`.
;; Returns `dir` unchanged if it isn't inside a repo (gix returns "").
(define (magit-toplevel dir)
  (let ((root (gix-toplevel dir)))
    (if (equal? root "") dir root)))

;; Porcelain entry helpers: a line is "XY path" (X = index, Y = worktree).
;; A rename/copy entry's path field is "OLD -> NEW"; the helpers below split it
;; so git operations get real pathspecs rather than the literal arrow string.
(define (entry-status e) (substring e 0 2))
(define (entry-path e) (substring e 3 (string-length e)))
(define (magit-char-at s i) (substring s i (+ i 1)))

;; The pathspecs a "OLD -> NEW" (or plain) section path covers — used for `add` /
;; `reset` / `checkout`, which must name every side of a rename.
(define (magit-pathspecs path) (split-many path " -> "))
;; The current on-disk path of a section: NEW for a rename, else the path itself.
;; Used wherever a single real file is needed (visit, blame, log, gitignore, diff).
(define (magit-newpath path)
  (let ((p (magit-pathspecs path))) (list-ref p (- (length p) 1))))

;; Map a porcelain status char (X for staged, Y for unstaged) to the label magit
;; shows in front of the file ("" when the status has no useful label).
(define (magit-label ch)
  (cond ((equal? ch "M") "modified")
        ((equal? ch "A") "new file")
        ((equal? ch "D") "deleted")
        ((equal? ch "R") "renamed")
        ((equal? ch "C") "copied")
        ((equal? ch "T") "typechange")
        ((equal? ch "U") "unmerged")
        (else "")))

;; The overlay face that colors a given label.
(define (magit-label-face label)
  (cond ((equal? label "modified") "magit-label-modified")
        ((equal? label "new file") "magit-label-new")
        ((equal? label "deleted")  "magit-label-deleted")
        ((equal? label "renamed")  "magit-label-renamed")
        (else "magit-label-other")))

;; Pad a label to a fixed column so the file names after it line up.
(define magit-label-width 11)
(define (magit-pad s width)
  (let ((len (utf8-length s)))
    (if (>= len width) (string-append s " ")
        (string-append s (string-repeat " " (- width len))))))

;; ONE `gix-status` call (no subprocess) gives the working tree AND the branch
;; line: porcelain-v1 entries plus a leading "## <branch>...<upstream> [ahead N,
;; behind M]" header, so branch name, upstream, and ahead/behind all come from
;; it. Untracked files are listed individually (like `--untracked-files=all`).
;; Renames read as delete+add (gix doesn't run rename detection) — magit still
;; stages/unstages each side correctly. Being subprocess-free, this is what makes
;; the live repo-watch refresh cheap.
(define (magit-porcelain-full)
  (let* ((lines  (gix-status *magit-dir*))
         (header (if (and (not (null? lines)) (starts-with? (car lines) "##")) (car lines) ""))
         (entries (filter (lambda (l) (not (starts-with? l "##"))) lines)))
    (cons (magit-parse-branch-line header) entries)))

;; Parse the "## …" header into (branch upstream ahead behind), all strings.
;; Handles: "## main", "## main...origin/main", "## main...origin/main [ahead 1,
;; behind 2]", "## No commits yet on main", "## HEAD (no branch)".
(define (magit-parse-branch-line header)
  (if (equal? header "")
      (list "" "" "0" "0")
      (let ((s (substring header 3 (string-length header))))  ; drop "## "
        (cond
          ((starts-with? s "No commits yet on ")
           (list (substring s 18 (string-length s)) "" "0" "0"))
          ((starts-with? s "HEAD (no branch)")
           (list "HEAD (detached)" "" "0" "0"))
          (else
           (let ((dots (split-many s "...")))               ; branch...upstream[ ab]
             (if (= (length dots) 1)
                 (list (car dots) "" "0" "0")               ; no upstream
                 (let ((br (split-many (string-join (cdr dots) "...") " [")))
                   (if (= (length br) 1)
                       (list (car dots) (car br) "0" "0")   ; upstream, in sync
                       (let ((ab (magit-parse-ab (car (split-many (cadr br) "]")))))
                         (list (car dots) (car br) (car ab) (cdr ab))))))))))))

;; "ahead 1, behind 2" / "ahead 1" / "behind 2" → (ahead . behind) strings.
(define (magit-trim-comma s)
  (if (ends-with? s ",") (substring s 0 (- (string-length s) 1)) s))
(define (magit-parse-ab s)
  (let loop ((toks (split-many s " ")) (ahead "0") (behind "0"))
    (cond ((null? toks) (cons ahead behind))
          ((and (equal? (car toks) "ahead") (not (null? (cdr toks))))
           (loop (cdr (cdr toks)) (magit-trim-comma (cadr toks)) behind))
          ((and (equal? (car toks) "behind") (not (null? (cdr toks))))
           (loop (cdr (cdr toks)) ahead (magit-trim-comma (cadr toks))))
          (else (loop (cdr toks) ahead behind)))))

;; Staged / unstaged / untracked entries are derived from ONE porcelain scan
;; (passed in as `entries`) rather than each re-running `git status`.
;; Staged / unstaged carry their status label: (label path).
(define (magit-staged entries)
  (map (lambda (e) (list (magit-label (magit-char-at e 0)) (entry-path e)))
       (filter (lambda (e)
                 (let ((x (magit-char-at e 0)))
                   (and (not (equal? x " ")) (not (equal? x "?")))))
               entries)))

(define (magit-unstaged entries)
  (map (lambda (e) (list (magit-label (magit-char-at e 1)) (entry-path e)))
       (filter (lambda (e)
                 (let ((y (magit-char-at e 1)))
                   (and (not (equal? y " ")) (not (equal? y "?")))))
               entries)))

(define (magit-untracked entries)
  (map entry-path
       (filter (lambda (e) (equal? (entry-status e) "??"))
               entries)))

;; --- branch / upstream introspection (for the header) -----------------------
;; Branch, upstream, and ahead/behind all come from the `--branch` status header
;; (see magit-parse-branch-line) — no dedicated rev-parse / rev-list spawns.

;; The "  (ahead N, behind M)" suffix for a Merge header — "" when in sync, or
;; one-sided when only ahead or only behind (matches magit's tracking display).
(define (magit-ab-string ab)
  (if (not ab)
      ""
      (let ((ahead (car ab)) (behind (cdr ab)))
        (cond ((and (equal? ahead "0") (equal? behind "0")) "")
              ((equal? behind "0") (string-append "  (ahead " ahead ")"))
              ((equal? ahead "0")  (string-append "  (behind " behind ")"))
              (else (string-append "  (ahead " ahead ", behind " behind ")"))))))

;; In-progress merge / rebase, read from the repo's git-dir state by gix.
(define (magit-merging?)  (equal? (gix-state *magit-dir*) "merge"))
(define (magit-rebasing?) (equal? (gix-state *magit-dir*) "rebase"))

;; --- confirmation for destructive operations --------------------------------
;; A one-shot thunk gated behind `y-or-n-p`; the answer arrives asynchronously
;; (minibuffer), so the action is captured as a closure and run only on "yes".
(define *magit-confirm-thunk* #f)
(define (magit-confirm prompt thunk)
  (set! *magit-confirm-thunk* thunk)
  (y-or-n-p prompt 'magit-confirm-yes))
(define (magit-confirm-yes ans)
  (let ((a *magit-confirm-thunk*))
    (set! *magit-confirm-thunk* #f)
    (when (and a (equal? ans "yes")) (a))))

;; --- async git (push / pull / fetch) ----------------------------------------
;; Network ops would freeze the UI synchronously, so stream them through a
;; subprocess. `/bin/sh -c "… 2>&1"` mirrors shell.scm's compile lane (git's
;; progress goes to stderr). Output is accumulated, not shown live — the output
;; primitives steal focus — and only surfaced in *magit-process* on failure.
(define *magit-async-out* "")
(define *magit-async-done* "")
(define (magit-run-async args done-msg)
  ;; lib-async's "magit" lane: one network op at a time (a second is refused),
  ;; C-g-cancellable. `exec` so git replaces the wrapper shell — the cancel
  ;; then signals git itself rather than an sh that would orphan it.
  (when (async-lane-run "magit" "/bin/sh"
                        (list "-c" (string-append "cd " (shell-quote *magit-dir*) " && exec git "
                                                  (string-join (map shell-quote args) " ")
                                                  " 2>&1"))
                        'magit-async-output 'magit-async-exit)
    (set! *magit-async-out* "")
    (set! *magit-async-done* done-msg)
    (message (string-append "git " (string-join args " ") "… (C-g cancels)"))))
(define (magit-async-output line)
  (set! *magit-async-out* (string-append *magit-async-out* line "\n")))
(define (magit-async-exit code)
  (let ((cancelled (async-lane-finish "magit")))
    (magit-refresh)
    (cond (cancelled (message "git cancelled"))
          ((equal? code "0") (message *magit-async-done*))
          (else
            (render-buffer "*magit-process*" "magit-log-mode"
                           (if (equal? (trim-end *magit-async-out*) "") "git failed"
                               (trim-end *magit-async-out*)) '())
            (message "git failed — see *magit-process*")))))
;; C-g in a magit buffer: kill a live push/pull/fetch (its exit callback then
;; reports the cancel), otherwise the normal keyboard-quit.
(define-command (magit-keyboard-quit)
  (async-lane-quit "magit"))

;; --- commit-message buffer helpers ------------------------------------------
(define magit-commit-comment-intro
  "# Please enter the commit message. Lines starting with '#' are ignored.\n#\n# Changes to be committed:\n")
;; Prefix each diff line with "# " so it shows as an ignored comment.
(define (magit-comment-diff raw)
  (string-join (map (lambda (l) (string-append "# " l))
                    (split-many (trim-end raw) "\n")) "\n"))
;; Drop comment lines (and trim) — the inverse, applied before committing.
(define (magit-strip-comments s)
  (trim-end (string-join
              (filter (lambda (l) (not (starts-with? l "#"))) (split-many s "\n"))
              "\n")))

;; --- transient switches (magit-style toggleable flags) ----------------------
;; The Rust transient is modal — any row key closes it. A "switch" row exploits
;; that: it toggles a flag (lib-transient's `transient-toggle-arg`), which then
;; re-opens the SAME popup (re-rendered with the new [x]/[ ] state), so the
;; popup appears to stay open while flags flip. Flags are namespaced
;; "popup:arg", so each popup clears just its own with `transient-clear-args`.
;; Action rows read the flags to assemble their git arguments.
;; A switch row's label: "[x] Text" when on, "[ ] Text" when off.
(define (magit-sw-label text flag)
  (string-append (if (transient-arg-active? flag) "[x] " "[ ] ") text))
;; The git args contributed by the enabled flags among `specs` ((flag . arg) …).
(define (magit-switch-args specs)
  (let loop ((s specs) (acc '()))
    (cond ((null? s) (reverse acc))
          ((transient-arg-active? (car (car s))) (loop (cdr s) (cons (cdr (car s)) acc)))
          (else (loop (cdr s) acc)))))

;; --- buffer construction ----------------------------------------------------
;; Emit accumulates lines + whole-line faces while tracking BOTH the line number
;; (for point→section mapping) and the byte offset (for sub-line overlay accents,
;; which the Rust overlay API addresses by byte). Sections record each file's
;; heading line and its diff body line range, so TAB can fold a section.

;; The line/face/byte/accent accumulation is lib-section's build state
;; (section-begin / section-line / section-accent / section-point-line /
;; section-point-byte); magit layers its own navigation tables on top:
(define *magit-sections* '())  ; (heading-line path type body-start body-end)
(define *magit-expanded* '())
(set! *magit-expanded* *magit-expanded*)  ; mutated in magit.scm; keep Steel from constant-folding  ; (type . path) keys the user has expanded; every
                               ; other file section is collapsed by default
                               ; (persists). Keyed by type AND path so expanding a
                               ; file in Unstaged doesn't also expand its Staged
                               ; counterpart when it moves groups. Bodies render
                               ; LAZILY: a collapsed file emits only its heading,
                               ; so TAB re-renders instead of unfolding in place.
(define *magit-hunks* '())     ; (start-line end-line file-header hunk-text type path)
;; Structural view (see "structural grouping" below): runs of hunks grouped by
;; their enclosing function. (heading-line body-start body-end type path context).
(define *magit-groups* '())
;; Groups the user has collapsed (default is expanded so a freshly-expanded file
;; reads like the line view). Keyed (type path context), persists across refresh.
(define *magit-collapsed-groups* '())
(set! *magit-collapsed-groups* *magit-collapsed-groups*)  ; mutated in magit.scm; keep Steel from constant-folding
(define *magit-commit-lines* '()) ; (line . ref) — commit/stash lines RET can show
;; (line . type) for each top-level section header ("Untracked files",
;; "Unstaged changes", "Staged changes"), so `s`/`u` on a header act on the
;; whole section (stage/unstage every file in it), like magit.
(define *magit-headings* '())
(define *magit-show-history* #t)  ; stashes/unpushed/unpulled — cheap via gix (no subprocess), so shown by default
;; When set, `magit-render` updates the buffer in place without stealing focus
;; (a background refresh, e.g. from `after-save-hook`). It also skips the sub-line
;; accent overlays, which target the *active* buffer — see magit-maybe-refresh.
(define *magit-quiet* #f)
(set! *magit-quiet* *magit-quiet*)  ; mutated in magit.scm; keep Steel from constant-folding
;; Whether `magit-open` created a split panel for `*magit*` (vs reusing an
;; existing pane). Used by `magit-quit` (`q`) to close the panel on exit when
;; Magit created it. Accessed via helpers so `magit.scm` mutates this binding.
(define *magit-created-window* #f)
(set! *magit-created-window* *magit-created-window*)
(define (magit-created-window?) *magit-created-window*)
(define (set-magit-created-window! v) (set! *magit-created-window* v))
;; Internal: #t while `magit-open` is switching/splitting into `*magit*` from
;; another buffer, so `magit-render` doesn't apply the old buffer's cursor row.
(define *magit-switched-window* #f)

(define (magit-emit text face) (section-line text face))

;; Section accessors over (heading-line path type body-start body-end).
(define (sec-heading s) (nth s 0))
(define (sec-path s) (nth s 1))
(define (sec-type s) (nth s 2))
(define (sec-body-start s) (nth s 3))
(define (sec-body-end s) (nth s 4))
;; Identity of a file section in *magit-expanded* — type AND path, so the same
;; file in Unstaged vs Staged folds independently.
(define (sec-key s) (cons (sec-type s) (sec-path s)))

;; Emit a file heading line "  <label>  <path>", coloring the label by its
;; status via a sub-line overlay accent (the path keeps the magit-file face).
;; An empty label (untracked files) just emits "  <path>".
(define (magit-emit-file-heading label path)
  (let ((byte (section-point-byte)))
    (if (equal? label "")
        (magit-emit (string-append "  " path) "magit-file")
        (begin
          (magit-emit (string-append "  " (magit-pad label magit-label-width) path)
                      "magit-file")
          ;; Accent just the label bytes (after the 2-space indent).
          (section-accent (+ byte 2) (+ byte 2 (utf8-length label))
                          (magit-label-face label))))))

;; --- diff rendering ---------------------------------------------------------

(define (magit-diff-face l)
  (cond ((starts-with? l "@@") "magit-hunk")
        ((starts-with? l "+") "magit-added")
        ((starts-with? l "-") "magit-removed")
        (else "magit-context")))

(define (magit-diff-marker? l)
  (or (starts-with? l "+") (starts-with? l "-")))  ; (+++/--- already filtered)

(define (magit-diff-marker-face l)
  (if (starts-with? l "+") "magit-add-marker" "magit-remove-marker"))

;; Emit one diff line, recording a 1-byte overlay accent on its +/- marker.
(define (magit-emit-diff-line l)
  (let ((byte (section-point-byte)))
    (magit-emit l (magit-diff-face l))
    (when (magit-diff-marker? l)
      (section-accent byte (+ byte 1) (magit-diff-marker-face l)))))

;; --- within-line word diff --------------------------------------------------
;; A `-`/`+` line pair usually differs in only part of the line. Highlight just
;; that part: trim the shared head and tail, paint the middle on a brighter face.
;; This is git's diff-highlight heuristic — it never changes the hunk TEXT (so
;; staging is unaffected), only adds overlay accents on the changed byte span.
;; Pairing happens only when a run of N removed lines is immediately followed by
;; N added lines (same as diff-highlight); otherwise lines stay whole-line lit.

;; Count of leading elements two CHAR LISTS share — one O(n) walk. (A per-char
;; `substring` loop is O(n²) here: Steel's substring is char-indexed, so every
;; call re-walks the string from the start, and long paired lines dominated the
;; render.) UTF-8 safe: string->list yields chars, not bytes.
(define (magit-common-prefix-chars a b)
  (let loop ((a a) (b b) (n 0))
    (if (and (pair? a) (pair? b) (equal? (car a) (car b)))
        (loop (cdr a) (cdr b) (+ n 1))
        n)))
;; Count of leading chars `a` and `b` share (char-indexed, UTF-8 safe).
(define (magit-common-prefix a b)
  (magit-common-prefix-chars (string->list a) (string->list b)))
;; Count of trailing chars shared, capped at `limit` so head and tail can't
;; overlap (e.g. a one-sided insertion).
(define (magit-common-suffix a b limit)
  (min limit (magit-common-prefix-chars (reverse (string->list a))
                                        (reverse (string->list b)))))
;; The changed middle of `a` relative to `b`, as a (start . end) CHAR range on
;; `a`. Empty (start = end) when `a`'s content is wholly shared (pure insertion
;; on the other side) — the caller then paints nothing.
(define (magit-change-span a b)
  (let* ((la (string->list a)) (lb (string->list b))
         (p (magit-common-prefix-chars la lb))
         (s (min (min (- (length la) p) (- (length lb) p))
                 (magit-common-prefix-chars (reverse la) (reverse lb)))))
    (cons p (- (length la) s))))

;; Emit diff line `l`, accenting its +/- marker AND its changed span vs the
;; paired line `other`. `removed?` selects the removed vs added word face. The
;; marker is one ASCII byte, so content starts at byte+1; the changed span's
;; byte offsets come from utf8-length of the content prefix (UTF-8 safe).
(define (magit-emit-intra-line l other removed?)
  (let ((byte (section-point-byte)))
    ;; Dim the whole modified line; the marker and changed span are re-brightened
    ;; by the overlays below. (Unpaired add/remove lines never reach here, so
    ;; they keep the medium body face from magit-emit-diff-line.)
    (magit-emit l (if removed? "magit-removed-dim" "magit-added-dim"))
    (section-accent byte (+ byte 1) (magit-diff-marker-face l))
    (let* ((c1 (substring l 1 (string-length l)))
           (c2 (substring other 1 (string-length other)))
           (span (magit-change-span c1 c2)))
      (when (> (cdr span) (car span))
        (section-accent (+ byte 1 (utf8-length (substring c1 0 (car span))))
                        (+ byte 1 (utf8-length (substring c1 0 (cdr span))))
                        (if removed? "magit-word-removed" "magit-word-added"))))))

;; The maximal leading run of `lines` whose members start with `prefix`, as
;; (run . rest).
(define (magit-split-run lines prefix)
  (let loop ((ls lines) (run '()))
    (if (and (not (null? ls)) (starts-with? (car ls) prefix))
        (loop (cdr ls) (cons (car ls) run))
        (cons (reverse run) ls))))

;; Emit a paired removed-run + added-run: the removed lines first (in file
;; order), each accented against its positional partner, then the added lines.
;; (Steel's `for-each` takes one list, so the runs are zipped with `map cons`.)
(define (magit-emit-paired-lines rem add)
  (for-each (lambda (p) (magit-emit-intra-line (car p) (cdr p) #t)) (map cons rem add))
  (for-each (lambda (p) (magit-emit-intra-line (car p) (cdr p) #f)) (map cons add rem)))

;; Emit a hunk body (the lines after the @@ header) with within-line word diff:
;; an N-removed / N-added block is paired and intra-highlighted; everything else
;; (context, the @@ line, unbalanced blocks) is emitted whole-line as before.
(define (magit-emit-hunk-body lines)
  (cond
    ((null? lines) #t)
    ((starts-with? (car lines) "-")
     (let* ((rsplit (magit-split-run lines "-"))
            (rem (car rsplit)) (after-rem (cdr rsplit))
            (asplit (magit-split-run after-rem "+"))
            (add (car asplit)) (after-add (cdr asplit)))
       (if (and (not (null? add)) (= (length rem) (length add)))
           (begin (magit-emit-paired-lines rem add)
                  (magit-emit-hunk-body after-add))
           (begin (for-each magit-emit-diff-line rem)
                  (magit-emit-hunk-body after-rem)))))
    (else
     (magit-emit-diff-line (car lines))
     (magit-emit-hunk-body (cdr lines)))))

;; Split a `git diff` into (header . hunks): the file header (lines before the
;; first @@) and each @@-hunk as its own string. The header + one hunk form a
;; valid patch for `git apply` (hunk-level staging).
(define (magit-parse-diff raw)
  (let loop ((lines (split-many raw "\n")) (header '()) (hunks '()) (cur '()) (in #f))
    (cond
      ((null? lines)
       (cons (join-lines (reverse header))
             (reverse (if in (cons (join-lines (reverse cur)) hunks) hunks))))
      ((starts-with? (car lines) "@@")
       (loop (cdr lines) header
             (if in (cons (join-lines (reverse cur)) hunks) hunks)
             (list (car lines)) #t))
      (in (loop (cdr lines) header hunks (cons (car lines) cur) #t))
      (else (loop (cdr lines) (cons (car lines) header) hunks cur #f)))))

;; --- bulk diff (one git call per section, not per file) ---------------------
;; A single `git diff` lists every changed file; splitting it per file lets one
;; invocation replace N. Each file's slice is byte-identical to what
;; `git diff -- <path>` prints, so magit-parse-diff and hunk-apply are unaffected.

;; Split bulk diff lines into per-file line-lists (each starts at "diff --git").
(define (split-diff-files lines)
  (let loop ((lines lines) (cur '()) (acc '()))
    (cond
      ((null? lines)
       (reverse (if (null? cur) acc (cons (reverse cur) acc))))
      ((and (starts-with? (car lines) "diff --git") (not (null? cur)))
       (loop (cdr lines) (list (car lines)) (cons (reverse cur) acc)))
      (else (loop (cdr lines) (cons (car lines) cur) acc)))))

;; The first line in `lines` with `prefix`, sans that prefix (or #f). File-header
;; lines precede any hunk body, so the header's path is always found first.
(define (chunk-prefixed lines prefix)
  (cond ((null? lines) #f)
        ((starts-with? (car lines) prefix)
         (substring (car lines) (string-length prefix) (string-length (car lines))))
        (else (chunk-prefixed (cdr lines) prefix))))

;; The work-tree path a chunk describes: from "+++ b/PATH", or "--- a/PATH" when
;; the new side is /dev/null (a deletion).
(define (chunk-path chunk)
  (or (chunk-prefixed chunk "+++ b/")
      (chunk-prefixed chunk "--- a/")))

;; path → diff-text hash per file in a bulk `git diff` (a hash, not an assoc
;; list — the per-file lookup would otherwise be O(files²)). trim-end first so
;; the last file's slice carries no trailing blank line (keeps its hunks
;; apply-clean).
(define (build-diff-map raw)
  (let loop ((chunks (if (equal? (trim-end raw) "")
                         '()
                         (split-diff-files (split-many (trim-end raw) "\n"))))
             (m (hash)))
    (if (null? chunks)
        m
        (loop (cdr chunks)
              (hash-insert m (chunk-path (car chunks)) (join-lines (car chunks)))))))

(define (diff-map-get dmap path)
  (or (hash-try-get dmap path) ""))

;; --- structural grouping ----------------------------------------------------
;; `git diff` already names the enclosing function on every hunk header
;; ("@@ -a,b +c,d @@ fn parse_expr"). The structural view groups a file's hunks
;; by that context under a collapsible sub-heading, so review steps function by
;; function (fold a reviewed fn, stage a whole fn) instead of hunk by hunk.
;; It's a pure reshaping of the SAME line hunks — no AST, no extra git. Toggle
;; with `v`. Live state is a plain global (like *magit-show-history*) so a toggle
;; takes effect on the very next render; set it in init.scm to change the default:
;;   (set! *magit-diff-view* "structural")
(define *magit-diff-view* "line")  ; "line" | "structural"
(set! *magit-diff-view* *magit-diff-view*)  ; mutated in magit.scm; keep Steel from constant-folding
(define (magit-structural?) (equal? *magit-diff-view* "structural"))

;; The funcname context of a hunk: everything after the second "@@" on its
;; header line, trimmed. "" when git emitted no context (top-of-file changes, or
;; a language with no funcname pattern) — those collapse into one "(top level)".
(define (magit-ltrim s)
  (if (and (> (string-length s) 0) (equal? (substring s 0 1) " "))
      (magit-ltrim (substring s 1 (string-length s)))
      s))
(define (magit-hunk-context hunk-text)
  (let ((parts (split-many (car (split-many hunk-text "\n")) "@@")))
    (if (>= (length parts) 3)
        (magit-ltrim (trim-end (string-join (cdr (cdr parts)) "@@")))
        "")))
(define (magit-group-display ctx) (if (equal? ctx "") "(top level)" ctx))

;; Partition hunks into (context hunk…) groups, merging only CONSECUTIVE hunks
;; that share a context (a function occupies a contiguous span in a diff, so its
;; hunks are always adjacent). Preserves file order.
(define (magit-group-hunks hunks)
  (let loop ((hs hunks) (ctx #f) (cur '()) (acc '()))
    (cond
      ((null? hs)
       (reverse (if (null? cur) acc (cons (cons ctx (reverse cur)) acc))))
      (else
       (let ((c (magit-hunk-context (car hs))))
         (if (and ctx (equal? c ctx))
             (loop (cdr hs) ctx (cons (car hs) cur) acc)
             (loop (cdr hs) c (list (car hs))
                   (if (null? cur) acc (cons (cons ctx (reverse cur)) acc)))))))))

;; Emit one hunk's lines and record it in *magit-hunks* (shared by both views,
;; so per-hunk `s`/`u`/`k` and partial-region staging work identically). The @@
;; header is emitted plainly; the body goes through the word-diff emitter. Line
;; count is unchanged (one emit per line), so hunk/group spans stay correct.
(define (magit-emit-one-hunk header hunk type path)
  (let ((hstart (section-point-line))
        (lines (split-many hunk "\n")))
    (magit-emit-diff-line (car lines))
    (magit-emit-hunk-body (cdr lines))
    (set! *magit-hunks*
          (cons (list hstart (section-point-line) header hunk type path) *magit-hunks*))))

;; Line view: hunks back to back, exactly as before the structural view existed.
(define (magit-emit-hunks-flat header hunks type path)
  (for-each (lambda (hunk) (magit-emit-one-hunk header hunk type path)) hunks))

;; A group sub-heading "    <context>  (N hunks)", indented under the file name.
(define (magit-emit-group-heading ctx n)
  (magit-emit (string-append "    " (magit-group-display ctx)
                             "  (" (int->string n) (if (= n 1) " hunk)" " hunks)"))
              "magit-group"))

;; Structural view: a sub-heading per funcname group, its hunks foldable as a
;; unit. Records each group's line span in *magit-groups* for fold/stage/nav.
(define (magit-emit-hunks-grouped header hunks type path)
  (for-each
    (lambda (grp)
      (let ((ctx (car grp)) (ghunks (cdr grp)) (ghead (section-point-line)))
        (magit-emit-group-heading ctx (length ghunks))
        (let ((gbody (section-point-line)))
          (for-each (lambda (hunk) (magit-emit-one-hunk header hunk type path)) ghunks)
          (set! *magit-groups*
                (cons (list ghead gbody (section-point-line) type path ctx) *magit-groups*)))))
    (magit-group-hunks hunks)))

;; Group accessors over (heading body-start body-end type path context).
(define (grp-heading g) (nth g 0))
(define (grp-body-start g) (nth g 1))
(define (grp-body-end g) (nth g 2))
(define (grp-type g) (nth g 3))
(define (grp-path g) (nth g 4))
(define (grp-context g) (nth g 5))
(define (grp-key g) (list (grp-type g) (grp-path g) (grp-context g)))

;; Emit a file heading + its diff, one hunk at a time; record each hunk's line
;; range + the patch material so `s`/`u`/`k` can act on a single hunk. In the
;; structural view the hunks are first grouped by enclosing function.
;; `entry` is (label path); `diff-text` is this file's slice of the section's
;; bulk diff (see build-diff-map). Lazy body: sections are collapsed by
;; default, so the diff is parsed + emitted (word-diff, accents, hunk records)
;; only for files the user has expanded — a collapsed file costs one heading
;; line, which is what keeps a many-file refresh cheap. Point can't sit inside
;; a collapsed body, so the missing hunk records are unreachable anyway.
(define (magit-emit-diff entry type diff-text)
  (let* ((label (car entry))
         (path (cadr entry))
         (heading (section-point-line)))
    (magit-emit-file-heading label path)
    (let ((body-start (section-point-line)))
      (when (member (cons type path) *magit-expanded*)
        (let* ((parsed (magit-parse-diff diff-text))
               (header (car parsed))
               (hunks (cdr parsed)))
          (if (magit-structural?)
              (magit-emit-hunks-grouped header hunks type path)
              (magit-emit-hunks-flat header hunks type path))))
      (set! *magit-sections*
            (cons (list heading path type body-start (section-point-line)) *magit-sections*)))))

;; #t when any of `files` ((label path) …) of `type` has been expanded — the
;; render needs a section's bulk diff at all only when some file will show it.
(define (magit-any-expanded? files type)
  (let loop ((fs files))
    (cond ((null? fs) #f)
          ((member (cons type (cadr (car fs))) *magit-expanded*) #t)
          (else (loop (cdr fs))))))

;; `dmap` is the section's bulk-diff map; each file pulls its slice by path.
(define (magit-emit-diff-section title files type dmap)
  (when (not (null? files))
    (set! *magit-headings* (cons (cons (section-point-line) type) *magit-headings*))
    (magit-emit (string-append title " (" (int->string (length files)) ")")
                "magit-section-heading")
    (for-each (lambda (f) (magit-emit-diff f type (diff-map-get dmap (magit-newpath (cadr f))))) files)
    (magit-emit "" #f)))

;; Untracked files have no index entry, so `git diff` skips them. Render one's
;; content directly (read-file — no subprocess; the old `git diff --no-index`
;; spawn cost a fork/exec PER FILE PER REFRESH) as an added-lines diff body: a
;; synthesized @@ header plus each line prefixed "+". Empty and binary files
;; (read-file yields "" for both) get no body — nothing to expand.
(define (magit-untracked-diff path)
  (let ((raw (read-file (path-join *magit-dir* (magit-newpath path)))))
    (if (equal? raw "")
        '()
        (let ((body (map (lambda (l) (string-append "+" l))
                         (split-many (trim-end raw) "\n"))))
          (cons (string-append "@@ -0,0 +1," (int->string (length body)) " @@") body)))))

;; Render each untracked file as a foldable section: its content shown as added
;; lines, with a body range so TAB folds/expands it like a tracked file. We do
;; NOT register hunks — staging/discarding an untracked file acts on the whole
;; file (`git add` / `git clean`), so `s`/`k` keep using the file-level path.
(define (magit-emit-file-section title files type)
  (when (not (null? files))
    (set! *magit-headings* (cons (cons (section-point-line) type) *magit-headings*))
    (magit-emit (string-append title " (" (int->string (length files)) ")")
                "magit-section-heading")
    (for-each (lambda (f)
                (let ((heading (section-point-line)))
                  (magit-emit-file-heading "" f)
                  (let ((body-start (section-point-line)))
                    ;; Lazy body: content is read + emitted only once the user
                    ;; expands the file (TAB re-renders) — a collapsed section
                    ;; costs nothing, however many untracked files there are.
                    (when (member (cons type f) *magit-expanded*)
                      (for-each magit-emit-diff-line (magit-untracked-diff f)))
                    (set! *magit-sections*
                          (cons (list heading f type body-start (section-point-line))
                                *magit-sections*)))))
              files)
    (magit-emit "" #f)))

;; Emit one commit/stash line "  <ref> <subject>", accenting the leading ref
;; (short hash or stash ref) and recording (line . ref) so RET can show it.
;; A trailing ":" on a stash ref ("stash@{0}:") is stripped for `git show`.
(define (magit-emit-commit line)
  (let* ((parts (split-many line " "))
         (tok (if (null? parts) "" (car parts)))
         (ref (if (ends-with? tok ":") (substring tok 0 (- (string-length tok) 1)) tok))
         (ln (section-point-line))
         (byte (section-point-byte)))
    (magit-emit (string-append "  " line) #f)
    (when (not (equal? tok ""))
      (section-accent (+ byte 2) (+ byte 2 (utf8-length tok)) "magit-hash")
      (set! *magit-commit-lines* (cons (cons ln ref) *magit-commit-lines*)))))

;; A titled section of commit/stash lines (no diff bodies, nothing to fold).
(define (magit-emit-commit-section title lines)
  (when (not (null? lines))
    (magit-emit (string-append title " (" (int->string (length lines)) ")")
                "magit-section-heading")
    (for-each magit-emit-commit lines)
    (magit-emit "" #f)))

;; The commit/stash ref on `line`, or #f.
(define (magit-commit-at-line line)
  (let loop ((cs *magit-commit-lines*))
    (cond ((null? cs) #f)
          ((= (car (car cs)) line) (cdr (car cs)))
          (else (loop (cdr cs))))))

;; Emit a header line "<label>   <branch> <rest>", accenting the branch name and
;; dimming the rest, so the label column / branch / detail read as three tiers.
;; `rest` is "" or starts with its own leading space.
(define magit-header-width 10)
(define (magit-emit-header label branch rest)
  (let* ((labelcol (magit-pad label magit-header-width))
         (byte (section-point-byte))
         (bstart (+ byte (utf8-length labelcol)))
         (bend (+ bstart (utf8-length branch))))
    (magit-emit (string-append labelcol branch rest) "magit-header")
    (section-accent bstart bend "magit-branch")
    (when (> (utf8-length rest) 0)
      (section-accent bend (+ bend (utf8-length rest)) "magit-context"))))

;; The section matching both `path` and `type`, or #f. Type-qualified because a
;; partially-staged file appears in BOTH Unstaged and Staged — point restore must
;; find the one in the group the cursor was actually in.
(define (magit-section-by-path-type path type)
  (let loop ((secs *magit-sections*))
    (cond ((null? secs) #f)
          ((and (equal? (sec-path (car secs)) path) (equal? (sec-type (car secs)) type))
           (car secs))
          (else (loop (cdr secs))))))

;; Apply overlay accents + folds AFTER render (they target the now-active buffer).
;; clear-overlays first so a refresh doesn't stack stale accents/folds.
;; File sections need no folds: bodies render lazily, so a collapsed file has
;; no body lines to hide. Only collapsed function groups (structural view,
;; inside an expanded file) still fold real lines away.
(define (magit-apply-overlays)
  (clear-overlays)
  (section-apply-accents)
  (for-each (lambda (g)
              (when (and (member (grp-key g) *magit-collapsed-groups*)
                         (> (grp-body-end g) (grp-body-start g)))
                (fold-lines (grp-body-start g) (grp-body-end g))))
            *magit-groups*))

;; --- point restore across refresh -------------------------------------------
;; A refresh rebuilds the buffer. Two cases:
;;   * The file at point is still in the SAME section group (hunk-level stage,
;;     fold toggle, partial unstage) → follow it, keeping the in-section offset.
;;     This keeps you on the hunk you were editing.
;;   * The file LEFT its group (e.g. you fully staged it, so it jumped from
;;     Unstaged to Staged) → don't chase it. Stay at the same screen line, where
;;     the next sibling has now shifted up — so you can keep staging down the list,
;;     which is what magit does.
(define (magit-capture-point)
  (if (equal? (current-buffer) "*magit*")
      (let ((s (magit-section-at-line (buffer-line))))
        (if s
            (list "section" (sec-path s) (sec-type s)
                  (- (buffer-line) (sec-heading s)) (buffer-line))
            (list "line" (buffer-line))))
      #f))

(define (magit-restore-point cap)
  (when cap
    (cond
      ((equal? (car cap) "section")
       (let* ((path (nth cap 1)) (type (nth cap 2)) (delta (nth cap 3)) (absline (nth cap 4))
              (s (magit-section-by-path-type path type)))
         (if s
             ;; Same file, same group → follow. Keep the offset only when the body
             ;; is visible (a collapsed section folds it), else land on the head.
             (let* ((d (if (member (cons type path) *magit-expanded*) delta 0))
                    (target (+ (sec-heading s) d)))
               (goto-line (min target (max (sec-heading s) (- (sec-body-end s) 1)))))
             ;; Moved out of its group → hold the line; the next item sits there now.
             (goto-line absline))))
      ((equal? (car cap) "line") (goto-line (nth cap 1))))))

;; Render the status buffer for the current *magit-dir* (no re-resolution).
(define (magit-render)
  (let ((cap (magit-capture-point))
        ;; The cursor's on-screen row before the redraw, so we can pin it back
        ;; afterward and the buffer doesn't visually jump (only meaningful when
        ;; *magit* is the focused buffer — the interactive refresh path).
        (row (window-cursor-row)))
    (section-begin)
    (set! *magit-sections* '())
    (set! *magit-hunks* '())
    (set! *magit-groups* '())
    (set! *magit-commit-lines* '())
    (set! *magit-headings* '())
    ;; ONE status scan (`--branch`) feeds the working-tree sections AND the
    ;; branch/upstream/ahead-behind header — no separate rev-parse/rev-list calls.
    (let* ((porc      (magit-porcelain-full))
           (binfo     (car porc))
           (entries   (cdr porc))
           (untracked (magit-untracked entries))
           (unstaged  (magit-unstaged entries))
           (staged    (magit-staged entries))
           (branch    (nth binfo 0))
           (up        (nth binfo 1))
           (ab        (if (equal? up "") #f (cons (nth binfo 2) (nth binfo 3))))
           (subject   (gix-head-subject *magit-dir*)))
      ;; Keep the mode-line branch slot in step with magit — a checkout or
      ;; branch op refreshes here without needing a fresh file visit.
      (set-mode-line-slot "git" branch)
      ;; --- header ---
      (magit-emit-header "Head:" (if (equal? branch "") "(no commits)" branch)
                         (if (equal? subject "") "" (string-append " " subject)))
      (when (not (equal? up ""))
        (magit-emit-header "Merge:" up (magit-ab-string ab)))
      (when (magit-merging?)
        (magit-emit "Merging — resolve conflicts, stage, then commit."
                    "magit-label-deleted"))
      (when (magit-rebasing?)
        (magit-emit "Rebase in progress." "magit-label-deleted"))
      (magit-emit "" #f)
      ;; --- working tree ---
      (magit-emit-file-section "Untracked files" untracked "untracked")
      ;; The bulk diff is computed only when some file in the section is
      ;; expanded — the common all-collapsed refresh does no diffing at all.
      (magit-emit-diff-section "Unstaged changes" unstaged "unstaged"
                               (if (magit-any-expanded? unstaged "unstaged")
                                   (build-diff-map (gix-diff *magit-dir*)) (hash)))
      (magit-emit-diff-section "Staged changes" staged "staged"
                               (if (magit-any-expanded? staged "staged")
                                   (build-diff-map (gix-diff-cached *magit-dir*)) (hash)))
      (when (and (null? untracked) (null? unstaged) (null? staged))
        (magit-emit "Nothing to commit, working tree clean." "magit-file")
        (magit-emit "" #f))
      ;; --- stashes + ahead/behind (lazy: 3 git calls only when shown, toggle
      ;;     with H — recent commits below always render) ---
      (if *magit-show-history*
          (begin
            (magit-emit-commit-section "Stashes" (gix-stash-list *magit-dir*))
            (when (not (equal? up ""))
              (magit-emit-commit-section (string-append "Unpushed to " up)
                                         (gix-log-range *magit-dir* "HEAD" up *magit-unpushed-limit*))
              (magit-emit-commit-section (string-append "Unpulled from " up)
                                         (gix-log-range *magit-dir* up "HEAD" *magit-unpushed-limit*))))
          (magit-emit "Press H to show stashes / unpushed / unpulled."
                      "magit-context"))
      ;; --- recent commits (shown by default, one gix rev-walk) ---
      (magit-emit-commit-section "Recent commits"
                                 (gix-log-oneline *magit-dir* 10)))
    (if *magit-quiet*
        ;; Background refresh: update in place (works on an inactive pane) and
        ;; skip overlays — they'd paint onto whatever buffer is in front.
        (render-buffer-quiet "*magit*" "magit-status"
                             (section-text) (section-line-faces))
        (begin
          (render-buffer "*magit*" "magit-status"
                         (section-text) (section-line-faces))
          (magit-apply-overlays)
          (magit-restore-point cap)
          ;; Pin the cursor's line back to the same screen row it was on, so
          ;; restoring point doesn't scroll the buffer under the user. Skip
          ;; when `magit-open` just switched from another buffer (its row
          ;; belongs to the old buffer, not `*magit*`).
          (when (not *magit-switched-window*)
            (scroll-cursor-to-row row))))
    ;; Watch the whole repo so changes from anywhere — CLI git, other editors,
    ;; saves in other windows — refresh the status live (see magit-on-fs-change).
    ;; Replace-per-owner, so switching repos re-points the watch.
    (when (and (not (equal? *magit-dir* "")) (not (equal? *magit-dir* ".")))
      (watch-tree "magit" (list *magit-dir*)))))

;; Optional scoping hook: a thunk returning the git work-tree magit should scope
;; to, or #f. perspectives.scm installs one so magit FOLLOWS THE TITLE-BAR
;; project — the title bar is the user's project selector, so magit tracks it
;; rather than whatever buffer happens to be current. Declared here (perspectives.scm
;; requires magit.scm) so the installer needn't be known to magit at
;; definition time; stays #f if perspectives is unloaded. Installers MUST use
;; the setter below: a raw top-level `set!` from a later-loaded file mutates a
;; binding magit-current-repo never reads (Steel resolves free identifiers at
;; definition time); a set! inside this magit-defined function mutates the one
;; it does.
(define *magit-scope-hook* #f)
(define (set-magit-scope-hook! f) (set! *magit-scope-hook* f))

;; The git work-tree magit should operate on, or #f when none applies.
;;
;; When the active buffer is an embedded terminal (`major-mode` = "term"),
;; detects the git repo enclosing the terminal's live working directory
;; (tracked via OSC 7 and published to `buffer-directory`) so `C-x g` /
;; `M-x magit` opens Magit for whatever repo the terminal is currently in
;; (and refuses when the terminal is outside any git repo).
;;
;; Otherwise prefers the title-bar project (via *magit-scope-hook*); with no
;; active perspective it falls back to the CURRENT file buffer's work-tree. A
;; fileless buffer (e.g. *scratch*, *Messages*) resolves to #f under the
;; fallback so launching magit from *scratch* never silently opens whatever
;; repo the app happened to be started in.
(define (magit-current-repo)
  (if (equal? (major-mode) "term")
      (let ((top (gix-toplevel (buffer-directory))))
        (and (not (equal? top "")) top))
      (or (and *magit-scope-hook* (*magit-scope-hook*))
          (and (not (equal? (buffer-file-name) ""))
               (let ((top (gix-toplevel (buffer-directory))))
                 (and (not (equal? top "")) top))))))

;; Where `magit-status` / `magit-status-in` displays `*magit*` when it isn't
;; already visible in a panel of the current tab group:
;;   "split-right"  (default) — open in a new right split panel
;;   "split-below"            — open in a new bottom split panel
;;   "other-window"           — reuse another panel if one exists, else split right
;;   "same-window"            — replace the current buffer in the active panel
(define (magit-display-mode)
  (let ((m (get-option "magit-display-mode")))
    (if (and (string? m) (not (equal? m ""))) m "split-right")))

;; Ensure `*magit*` is displayed in the target panel (focusing an existing
;; `*magit*` panel in the current tab group, or opening one per
;; `magit-display-mode`), then render.
(define (magit-open)
  (let* ((existing (get-buffer-window "*magit*"))
         (cur-win  (selected-window))
         (cur-buf  (current-buffer))
         (switched #f))
    (cond
      ;; Already shown in a panel in the current tab group: focus it (if not
      ;; already focused) and refresh in place, preserving `*magit-created-window*`.
      ((>= existing 0)
       (when (not (= existing cur-win))
         (select-window existing)
         (set! switched #t)))
      ;; Already inside a magit sub-buffer (e.g. `*magit-log*`, `*magit-commit*`):
      ;; return to `*magit*` in the same panel instead of spawning another split.
      ((starts-with? cur-buf "*magit")
       (set! switched (not (equal? cur-buf "*magit*"))))
      ;; Not visible in this tab group: honor `magit-display-mode`.
      (else
       (set! switched #t)
       (let ((mode (magit-display-mode)))
         (cond
           ((equal? mode "same-window")
            (set-magit-created-window! #f))
           ((equal? mode "other-window")
            (if (> (length (window-list)) 1)
                (begin
                  (set-magit-created-window! #f)
                  (other-window))
                (begin
                  (set-magit-created-window! #t)
                  (split-window-right)
                  (other-window))))
           ((equal? mode "split-below")
            ;; Don't split a narrow left file-tree sidebar in half.
            (when (and (equal? cur-buf "*dired-sidebar*")
                       (> (length (window-list)) 1))
              (other-window))
            (set-magit-created-window! #t)
            (split-window-below)
            (other-window))
           (else
            ;; Default: "split-right"
            (when (and (equal? cur-buf "*dired-sidebar*")
                       (> (length (window-list)) 1))
              (other-window))
            (set-magit-created-window! #t)
            (split-window-right)
            (other-window))))))
    (set! *magit-switched-window* switched)
    (magit-render)
    (set! *magit-switched-window* #f)))

;; Launch: when the active buffer is a remote multiplexed buffer (terminal or
;; file), open Magit on that remote host for its live directory. Otherwise
;; scope to the active terminal's git repo, the title-bar project, or the
;; current file buffer's repo, then display and render. With none available, a
;; refresh from inside a *magit…* buffer keeps the repo we're already viewing;
;; any other buffer isn't part of a repo, so refuse (like projectile).
(define-command (magit-status)
  (let ((remote-host (multiplexer-remote-buffer-host (current-buffer))))
    (if (not (equal? remote-host ""))
        (multiplexer-open-magit remote-host "")
        (let ((repo (magit-current-repo)))
          (cond
            (repo (set! *magit-dir* repo) (magit-open))
            ((starts-with? (current-buffer) "*magit") (magit-open))
            (else (message "Not inside a git repository")))))))

;; Open magit on an explicitly chosen directory (the override path — used by the
;; Helm picker below, or callable directly for any repo).
(define (magit-status-in dir)
  (set! *magit-dir* (magit-toplevel dir))
  (magit-open))

;; Point *magit-dir* at the title-bar project (or the current buffer's repo when
;; no perspective is active); returns #t on success, #f when nothing resolves (so
;; callers can refuse). M-x entry points reachable from a file buffer (log,
;; dispatch) need this, or they'd inherit a stale/default *magit-dir* and operate
;; on the wrong repo. Inside a *magit…* buffer with no resolvable repo the
;; directory is already resolved, so succeed.
(define (magit-ensure-dir)
  (let ((repo (magit-current-repo)))
    (cond
      (repo (set! *magit-dir* repo) #t)
      ((starts-with? (current-buffer) "*magit") #t)
      (else #f))))

;; Refresh re-runs git for the SAME repo (never re-resolves).
(define (magit-refresh) (magit-render))

;; H: toggle the stashes / unpushed / unpulled block. Hidden by default so the
;; common refresh skips its 3 extra `git log`/`stash` calls; recent commits
;; always render regardless.
(define (magit-toggle-history)
  (set! *magit-show-history* (not *magit-show-history*))
  (magit-refresh))

;; The section (file) whose heading or diff body contains `line`, or #f.
(define (magit-section-at-line line)
  (let loop ((secs *magit-sections*))
    (cond ((null? secs) #f)
          ((let ((s (car secs)))
             (or (= (sec-heading s) line)
                 (and (>= line (sec-body-start s)) (< line (sec-body-end s)))))
           (car secs))
          (else (loop (cdr secs))))))

