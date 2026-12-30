;; requires: core shell

;; term.scm — embedded terminal emulator (rustty-backed).
;;
;; `M-x term` (or `ansi-term`) opens a full VT/ANSI terminal running your login
;; shell in a read-only `term-mode` buffer. While that buffer is focused, almost
;; every key — including C-c, C-r, arrows, Tab — is sent straight to the shell;
;; `C-x`, `Cmd` chords, the alt leader, and `terminal-passthrough-keys` (`alt-x`
;; and `alt-:` by default) stay with the editor so window, buffer, and command
;; shortcuts still work. The mouse wheel scrolls the terminal's scrollback.

;; Empty buffer name lets the backend auto-name each terminal after its active
;; AI agent, shell + running/last command, or launched program (e.g. `zsh`,
;; `zsh · cargo test`, `Claude · Fix terminal naming`), uniquifying duplicates
;; with `<2>`, `<3>`, etc. Calling `(make-terminal "custom" ...)` with a
;; non-empty name keeps the explicit name and reuses any existing buffer with
;; that name.
;; Preferred starting directory for a new terminal in the current tab group:
;; - When the active tab group has a directory (from the focused pane or a
;;   sibling lead pane): keep a live terminal's exact CWD, or resolve a file's
;;   parent to its enclosing project root (falling back to the parent itself).
;;   This scopes terminals to their tab group instead of leaking a stale global
;;   perspective from another tab group.
;; - When the tab group has no directory of its own (e.g. sole *scratch*,
;;   [No Name], *welcome*, or a headless snapshot), fall back to
;;   `(project-directory)`.
(define (terminal-directory)
  (let ((tg-dir (tab-group-directory)))
    (if (and (string? tg-dir) (not (equal? tg-dir "")))
        (if (tab-group-directory-is-terminal?)
            tg-dir
            (or (project-root tg-dir) tg-dir))
        (project-directory))))

(define (term-open-args-in program args dir)
  (make-terminal "" program args dir)
  (message "Terminal opened — keys go to the shell; C-x, M-x, and M-: go to the editor"))

(define (term-open program) (term-open-args program (list)))
(define (term-open-args program args)
  (term-open-args-in program args (terminal-directory)))

;; The login shell ("" = the backend picks $SHELL / the default shell).
;; When Remote-Focused Mode is active for a multiplexer host, spawns a new
;; terminal on that remote host instead.
(define (term)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        (multiplexer-spawn-terminal focused "")
        (term-open ""))))
(define (ansi-term) (term))

;; Open a login shell in a specific directory `dir` (empty string falls back to
;; the backend default). Used by the title-bar `+` new-tab button so new
;; workspace-tab terminals always start in `$HOME` rather than inheriting a
;; sticky perspective or the previous tab's directory.
(define (term-in-directory dir)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        (multiplexer-spawn-terminal focused "")
        (term-open-args-in "" (list) dir))))

;; Open a specific program in a specific directory `dir` (empty string falls
;; back to the backend default). Used by the title-bar `+` hold-click menu so
;; coding agents and CLI programs launched in a new workspace tab start in
;; `$HOME` (matching `+` -> Terminal) rather than the previous tab's directory.
(define (term-open-in-directory program dir)
  (term-open-args-in program (list) dir))

;; Open a terminal running a specific program (M-x term-run). The input is a
;; command line: its first word is the program, the rest its arguments
;; (`htop -d 5` used to try to exec a binary literally named "htop -d 5").
(define (term-run-command line)
  (let ((words (remove-equal "" (split-many line " "))))
    (if (null? words)
        (message "No program given")
        (term-open-args (car words) (cdr words)))))
(define (term-run) (read-string "Run program: " 'term-run-command))

;; OSC 133 semantic prompt navigation, output copy/buffer, and scrollback search.
(define (term-prev-prompt) (terminal-prev-prompt))
(define (term-next-prompt) (terminal-next-prompt))
(define (term-copy-last-output) (terminal-copy-last-output))
(define (term-open-last-output) (terminal-open-last-output))
(define (term-search) (terminal-search))

;; Render the last OSC 133 command output in `*Term Output*` using `compile-mode`,
;; parsing compiler/test errors so `Enter` and `M-g n` / `M-g p` jump straight to source.
(define (term-display-last-output dir cmd exit-code text)
  (let* ((header (string-append
                  (if (equal? cmd "") "Terminal output" (string-append "$ " cmd))
                  (if (equal? exit-code "") "" (string-append "  [exit " exit-code "]"))))
         (body-lines (if (equal? text "") (list) (split-many text "
")))
         (all-lines (cons header (cons "" body-lines))))
    (set! *compile-dir* dir)
    (set! *compile-errors* '())
    (set! *compile-idx* -1)
    (set! *next-error-source* "compile")
    (let loop ((ls body-lines) (ln 2) (faces '()))
      (if (null? ls)
          (let ((content (join-lines all-lines))
                (faced (reverse faces)))
            (if (>= (get-buffer-window "*Term Output*") 0)
                (render-buffer "*Term Output*" "compile-mode" content faced)
                (let ((orig (selected-window)))
                  (split-window-below)
                  (other-window)
                  (render-buffer "*Term Output*" "compile-mode" content faced)
                  (select-window orig)))
            (let ((n (length *compile-errors*)))
              (message (if (> n 0)
                           (string-append "Opened *Term Output* (" (int->string n) " error(s) — M-g n to jump)")
                           "Opened *Term Output*"))))
          (let* ((line (car ls))
                 (m (compile-match line))
                 (face (if m
                           (if (string-contains? (string-downcase line) "warning")
                               "compilation-warning"
                               "compilation-error")
                           #f)))
            (when m
              (set! *compile-errors*
                    (cons (list ln (nth m 0) (nth m 1) (nth m 2) face)
                          *compile-errors*)))
            (loop (cdr ls)
                  (+ ln 1)
                  (if face (cons (list ln face) faces) faces)))))))

(register-command 'term)
(register-command 'ansi-term)
(register-command 'term-run)
(register-command 'term-prev-prompt)
(register-command 'term-next-prompt)
(register-command 'term-copy-last-output)
(register-command 'term-open-last-output)
(register-command 'term-search)

;; Mode-local shortcuts that stay with the editor (`cmd-*` chords bypass the PTY).
(define-key "term" "cmd-up" 'term-prev-prompt)
(define-key "term" "cmd-down" 'term-next-prompt)
(define-key "term" "cmd-f" 'term-search)
(define-key "term" "shift-cmd-c" 'term-copy-last-output)
(define-key "term" "shift-cmd-o" 'term-open-last-output)

;; When the shell exits (`exit`, C-d), kill its buffer and close any split pane
;; showing it rather than leave a dead terminal (or a replacement buffer) behind.
;; Opt out in init.scm with
;; (remove-hook "terminal-exit-hook" "term-kill-on-exit").
(define (term-kill-on-exit name) (kill-buffer-and-window-named name))
(add-hook "terminal-exit-hook" "term-kill-on-exit")

;; When clicking a terminal header's split icon, spawn a fresh terminal in the
;; new split rather than mirroring the same PTY. Override in init.scm with e.g.
;; (set-option "split-action:term" "same").
(set-option "split-action:term" "term")

;; A convenient default binding (Emacs uses no global key for term; pick the
;; project leader prefix). Users can rebind in init.scm.
(define-key "fundamental" "ctrl-c ctrl-t" 'term)
