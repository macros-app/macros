;; requires: core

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
(define (term-open program) (term-open-args program (list)))
(define (term-open-args program args)
  ;; Launch in the SELECTED project (title-bar perspective), not whatever
  ;; buffer is current, so switching projects repoints new terminals too.
  (make-terminal "" program args (project-directory))
  (message "Terminal opened — keys go to the shell; C-x, M-x, and M-: go to the editor"))

;; The login shell ("" = the backend picks $SHELL / the default shell).
;; When Remote-Focused Mode is active for a multiplexer host, spawns a new
;; terminal on that remote host instead.
(define (term)
  (let ((focused (multiplexer-focused-host)))
    (if (not (equal? focused ""))
        (multiplexer-spawn-terminal focused "")
        (term-open ""))))
(define (ansi-term) (term))

;; Open a terminal running a specific program (M-x term-run). The input is a
;; command line: its first word is the program, the rest its arguments
;; (`htop -d 5` used to try to exec a binary literally named "htop -d 5").
(define (term-run-command line)
  (let ((words (remove-equal "" (split-many line " "))))
    (if (null? words)
        (message "No program given")
        (term-open-args (car words) (cdr words)))))
(define (term-run) (read-string "Run program: " 'term-run-command))

;; OSC 133 semantic prompt navigation, output copy, and scrollback search.
(define (term-prev-prompt) (terminal-prev-prompt))
(define (term-next-prompt) (terminal-next-prompt))
(define (term-copy-last-output) (terminal-copy-last-output))
(define (term-search) (terminal-search))

(register-command 'term)
(register-command 'ansi-term)
(register-command 'term-run)
(register-command 'term-prev-prompt)
(register-command 'term-next-prompt)
(register-command 'term-copy-last-output)
(register-command 'term-search)

;; Mode-local shortcuts that stay with the editor (`cmd-*` chords bypass the PTY).
(define-key "term" "cmd-up" 'term-prev-prompt)
(define-key "term" "cmd-down" 'term-next-prompt)
(define-key "term" "cmd-f" 'term-search)
(define-key "term" "shift-cmd-c" 'term-copy-last-output)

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
