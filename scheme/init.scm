;; requires: core fundamental

;; Startup. Loaded after the keymaps; a good place for user customization
;; (set-face, load-theme, define-key, …).
;;
;; This is the BUILT-IN default config. Your personal config is loaded after it
;; (and can override anything here) from the first of:
;;   $XDG_CONFIG_HOME/macros/init.scm   (if XDG_CONFIG_HOME is set)
;;   ~/.config/macros/init.scm          (macOS + Linux)
;;   %APPDATA%/macros/init.scm          (Windows)
;; If none exists, the editor just uses these defaults. Your init.scm can split
;; itself across files with `(include "other.scm")`, resolved relative to the
;; config directory; `(load "/abs/path.scm")` works for absolute paths.

;; Select the default theme (see scheme/themes/*.scm, or drop custom `*.scm`
;; themes in `~/.config/macros/themes/`). A string also works.
(load-theme 'macros-dark)

;; Editor options (defaults live in Rust; override them here). Values are typed:
;; pass a number, a boolean (#t / #f), or a string — a "string" works too and is
;; coerced to the option's declared type.
(set-option "font-family" "Lilex")           ; single family name; must be installed
;; (set-option "font-fallbacks" "")          ; comma-separated fallback font families tried before bundled Symbols Nerd Font Mono and platform symbol fallbacks
(set-option "font-size" 13)
(set-option "line-height" 20)
(set-option "tab-width" 4)            ; spaces per auto-indent step, all languages (Lisp body offset too)
;; (set-option "indent-tabs-mode" #f)        ; indent with tabs instead of spaces (supports per-mode, e.g. indent-tabs-mode:go)
;; Completion popup (corfu-style). Behaviour is in Rust; policy lives here.
(set-option "completion-style" "popup")     ; "popup" or "minibuffer"
(set-option "completion-auto" #t)            ; pop up automatically while typing
(set-option "completion-auto-prefix" 1)      ; min chars before auto-popup
(set-option "completion-max-rows" 10)        ; visible rows in the popup
(set-option "completion-show-detail" #t)     ; show signature/type next to name
(set-option "completion-show-kind" #t)       ; show kind tag (fn, var, kw, …)
;; (set-option "completion-case-insensitive" #f) ; ignore case when filtering completions
;; (set-option "completion-fuzzy" #f)            ; use nucleo fuzzy matching in the completion popup

;; Cursor shape: "auto" (block in evil normal/visual, bar otherwise), "bar", "block".
(set-option "cursor-style" "auto")
(set-option "cursor-width" 2)                ; bar width in px
;; Line-number gutter (Emacs display-line-numbers-mode). Per major mode; on by
;; default for every mode (the dired-sidebar tree opts out — see dired-sidebar.scm).
;; Toggle the current mode live with M-x line-numbers-mode, or override one mode:
;;   (set-option "line-numbers:dired-sidebar-mode" #f)
(set-option "line-numbers" #t)
;; (set-option "line-numbers-style" "absolute") ; "absolute", "relative", or "hybrid" (supports per-mode)
;; Scroll bar on each pane's right edge (Emacs scroll-bar-mode). On by default.
;; Toggle live with M-x scroll-bar-mode.
(set-option "scroll-bar" #t)
;; Mode line location: always shown in one position — either "top" (default,
;; each pane's top title bar carrying mode-line info plus split/collapse/close
;; buttons) or "bottom" (classic Emacs-style status bar at the bottom of the
;; frame). Swap between them live with M-x toggle-mode-line-position.
(set-option "mode-line-position" "top")
;; What clicking a buffer header's split icon opens in the new pane. Per major
;; mode (`split-action:<mode>`): "term" (default: new terminal), "same" (same
;; buffer), "new" (empty buffer), "scratch", or any command name (e.g.
;; "find-file", "switch-buffer").
(set-option "split-action" "term")
;; Show the welcome screen when Macros launches with no files and no restored
;; session (on by default). When off, startup opens `startup-buffer` instead.
(set-option "show-welcome-screen" #t)
;; Default buffer type opened for new tabs/buffers, and on empty launch when
;; `show-welcome-screen` is #f: "empty" (default), "terminal", "prose", or
;; "scratch".
(set-option "startup-buffer" "empty")
;; Items shown when press-and-holding the title-bar "+" button. Each entry is:
;;   - (list label icon command [arg]) or (list label command)
;;   - (hash 'label "..." 'icon "..." 'command 'cmd ['arg "..."] | 'program "cli")
;;   - 'separator (or "---") to insert a horizontal divider line between groups
;;   - 'agents to expand into detected AI coding agents installed on PATH
;; Override or extend `(default-new-buffer-menu)` in your init.scm:
;; (set-option "new-buffer-menu"
;;   (append (default-new-buffer-menu)
;;           (list 'separator
;;                 (list "Git Status" "git" 'magit-status))))
;; Restore previously opened files, terminals, and window layout on launch (off by default).
(set-option "restore-last-opened-files" #f)
;; Embedded terminal options (defaults live in Rust; override them here).
;; A live terminal grabs the keyboard; let M-x and M-: through to the editor
;; (C-x, Cmd chords, and the alt leader always pass through; set to "" to send
;; M-x/M-: to the shell as well).
(set-option "terminal-passthrough-keys" "alt-x alt-:")
;; (set-option "terminal-shell" "")                 ; "" = OS default ($SHELL); e.g. "/bin/zsh"
;; (set-option "terminal-login-shell" #t)           ; launch the shell as a login shell (-l on Unix)
;; (set-option "terminal-term" "xterm-256color")    ; TERM environment variable
;; (set-option "terminal-scrollback" 10000)         ; scrollback history lines (0..1000000)
;; (set-option "terminal-cursor-style" "block")     ; "block", "bar", or "underline"
;; (set-option "terminal-bold-is-bright" #f)        ; map bold ANSI 0..7 to bright 8..15
;; (set-option "terminal-shell-integration" #t)     ; auto-inject OSC 7 + OSC 133 for zsh/bash/fish
;; (set-option "terminal-clipboard-policy" "write-only") ; OSC 52: "write-only", "allow", or "deny"
;; (set-option "terminal-prompt-gutter" #f)         ; optional OSC 133 status bars in the left gutter
;; (set-option "terminal-font-family" "")           ; "" = inherit editor font-family
;; (set-option "terminal-font-size" 0)              ; 0 = inherit editor font-size
;; (set-option "terminal-line-height" 0)            ; 0 = inherit editor line-height
;; Width (px) of the line between split windows. Also the drag-to-resize hit
;; area — raise it (e.g. 3) if the divider is hard to grab with the mouse.
(set-option "divider-width" 1)

;; Editing & display behaviour. All shown at their built-in defaults — uncomment
;; and flip a value to change it. Several are per-major-mode: append `:<mode>`
;; to the name to override one mode, e.g. (set-option "hl-line:magit-status-mode" #t).
;; (set-option "electric-indent" #t)     ; auto-indent on RET, reindent on TAB; #f → plain newline
;; (set-option "show-paren" #t)          ; highlight the matching bracket at point (off in prose modes)
;; (set-option "word-wrap" #t)           ; soft-wrap long lines; #f → truncate + horizontal scroll
;; (set-option "scroll-margin" 0)        ; vertical scrolloff in lines (0..50)
;; (set-option "hscroll-margin" 1)       ; horizontal scroll margin in chars when word-wrap is off (0..50)
;; (set-option "fill-column" 80)         ; wrap/ruler column (supports per-mode, e.g. fill-column:rust)
;; (set-option "fill-column-indicator" #f) ; draw a 1px vertical ruler at fill-column (supports per-mode)
;; (set-option "require-final-newline" #f) ; append trailing newline on save for non-empty text files (per-mode)
;; (set-option "delete-trailing-whitespace-on-save" #f) ; strip trailing spaces/tabs before saving (per-mode)
;; (set-option "hl-line" #f)             ; highlight the cursor's line (off by default)
;; (set-option "magit-display-mode" "split-right") ; "split-right", "split-below", "other-window", or "same-window"
;; (set-option "buffer-bevel" #f)        ; rounded, beveled buffer & minibuffer cards (off by default)
;; (set-option "liquid-glass" #t)        ; translucent glass chrome & frosted floating overlays
;; (set-option "title-bar-opacity" 0.8)  ; title-bar & outer chrome opacity (0.0..1.0, or #f / "auto" for platform default)
;; (set-option "diagnostics-gutter" #t)  ; colored dot in the gutter on lines with LSP diagnostics
;; (set-option "cursor-blink" #t)        ; #f → steady (non-blinking) cursor, no idle redraw
;; (set-option "cursor-blink-interval" 530) ; blink half-period in ms (min 60)
;; (set-option "completion-capf" #t)     ; consult Scheme completion-at-point fns before the LSP
;; (set-option "auto-revert" #f)         ; re-read unmodified buffers when the file changes on disk
;; (set-option "auto-update" #t)         ; check macros.dev for a newer release at launch (daily)
;; (set-option "notify-on-finish" #t)    ; OS notification banner when a buffer finishes while unfocused

;; Fast search (ripgrep as a library) — used by projectile find-file & grep.
;; .gitignore/.ignore are respected automatically; add extra rules here.
;; (search-exclude "target")        ; skip a directory or glob
;; (search-exclude "*.min.js")
;; (search-include "*.rs")          ; whitelist: only walk matching files
;; (set-search-option "hidden" #t)               ; include dotfiles
;; (set-search-option "respect-gitignore" #f)
;; (set-search-option "max-depth" 8)

;; Helm selection panel.
(set-option "helm-fuzzy" #t)                 ; fuzzy (nucleo, fzf-style) vs substring
(set-option "helm-height" 0.5)               ; fraction of the window height
(set-option "helm-bevel-top" 1)              ; bevel edge widths in px (per side)
(set-option "helm-bevel-right" 0)
(set-option "helm-bevel-bottom" 0)
(set-option "helm-bevel-left" 0)

;; Language servers are OPT-IN: none are configured out of the box except the
;; built-in (in-process) Scheme server. Declare the languages you want in
;; ~/.config/macros/init.scm with the ergonomic `(lsp-language …)` form; each
;; server then starts lazily when a matching file is opened, provided its binary
;; is on PATH. A ready-to-copy template for the common servers (the set Macros
;; used to configure automatically) is in the DEFAULT LANGUAGE CONFIGURATION
;; block at the end of lsp.scm; the examples below show the form. (Syntax
;; highlighting is separate — it comes from the bundled grammars and is always on.)

;; Language-server stderr is always captured into *lsp-log* — open it with
;; C-h l (M-x list-lsp-log); it streams live once open. Set this to "true" if you
;; want it to auto-pop in a split when a server starts (once per language).
(set-option "lsp-log-on-start" #f)
;; (set-option "lsp-live-debounce-ms" 300) ; debounce delay (ms) for live inlay hints / semantic tokens

;; Tip: in YOUR config (~/.config/macros/init.scm, loaded after the built-ins)
;; you can set a whole language up at once with the ergonomic `lsp-language`
;; form, including format-on-save, server settings, and feature toggles:
;;
;;   (lsp-language "rust"
;;     'extensions     '("rs")
;;     'command        "rust-analyzer"
;;     'init-options   (hash 'check (hash 'command "clippy")) ; sent in initialize
;;     'settings       (hash 'rust-analyzer (hash 'cargo (hash 'allFeatures #t)))
;;     'format-on-save 'lsp)              ; LSP formatting on save
;;
;;   (lsp-language "go"
;;     'extensions     '("go")
;;     'command        "gopls"
;;     'format-on-save (list "gofmt")     ; or shell out to any formatter
;;     'inlay-hints    #t
;;     'semantic-tokens #t)
;;
;;   (lsp-language "python"
;;     'extensions     '("py")
;;     'command        "pylsp"
;;     'format-on-save (list "black" "-"))  ; black reads stdin with "-"
;;
;; `format-on-save` also accepts the name of your own Scheme function (a string)
;; if you want custom behaviour. before-save formatting runs synchronously; the
;; 'lsp variant formats via the server as part of the save.

;; Emacs keybindings by default. For Vim-style modal editing (vanilla evil:
;; plain Vim keys, no leader), add (evil-mode) to your ~/.config/macros/init.scm.

;; Third-party extensions: `package-install` clones a git repo into
;; <config-dir>/packages on first launch, optionally pins it to a commit/tag, and
;; loads it. Put these in YOUR ~/.config/macros/init.scm. M-x package-list /
;; package-update manage them. See the Packages doc for the full option list.
;;   (package-install "https://github.com/user/macros-foo"
;;     'ref    "v1.0"                       ; pin a commit/tag (recommended)
;;     'config (lambda () (set-option "foo-enabled" "true")))

(message "Macros ready — Steel runtime loaded")
