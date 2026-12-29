---
title: Configuration
description: The native Settings window, init.scm, how configuration loads, and every editor option.
---

# Configuration

Macros can be configured two ways that work together:

1. **The Settings window** (<kbd>Cmd-,</kbd> on macOS, <kbd>Ctrl-,</kbd> on Windows and Linux, <kbd>M-x</kbd> `settings` / `preferences`, or **Macros › Settings…**) — a native 7-tab window covering **General**, **Appearance**, **Editing**, **Languages & LSP**, **Plugins**, **Secrets**, and **Server**. Changes take effect immediately and save sparsely to `settings.json` in your config directory.
2. **`init.scm`** — an **R7RS Scheme program** evaluated at startup. It can set options, rebind keys, define commands, load themes, install packages, and call any of the editor's primitives.

At startup, configuration loads in this order:

```
built-in defaults  <  settings.json (Settings window)  <  init.scm
```

Anything set explicitly in `init.scm` wins over `settings.json`, and the Settings window marks those rows with an **Overridden by init.scm** badge alongside **Reset** and **Open init.scm** buttons.

## Config file location

The built-in defaults load first (they ship inside the binary), then `settings.json`, and finally your personal `init.scm`. Macros checks config directories in this order (using the first that exists):

| Priority | Condition | Path |
| --- | --- | --- |
| 1 | `$XDG_CONFIG_HOME` is set (any OS) | `$XDG_CONFIG_HOME/macros/` |
| 2 | macOS / Linux / Windows (if present) | `~/.config/macros/` |
| 3 | Windows fallback | `%APPDATA%\macros\` |

Both `init.scm` and `settings.json` live in that directory. If neither exists, the editor uses its built-in defaults.

### Splitting your config across files

```scheme
;; Resolved relative to the config directory:
(include "keys.scm")
(include "lsp.scm")

;; Absolute paths work too:
(load "/Users/me/dotfiles/macros/extra.scm")
```

## Editor options

Set options with `(set-option "name" value)`. Values are **typed** — pass a number, boolean (`#t` / `#f`), string, symbol, list, hash, or [secret reference](/docs/secrets#secrets-in-your-config), and scalar values are coerced to the option's type when you set them. (A quoted `"string"` still works for scalar options too, so older configs keep running.) These are the built-in defaults:

```scheme
;; Theme — see Themes & faces
(load-theme "macros-dark")

;; Typography
(set-option "font-family" "Lilex")
(set-option "font-size"   13)
(set-option "line-height" 20)
(set-option "tab-width"   4)

;; Completion popup (corfu-style) — see Completion
(set-option "completion-style"         "popup")  ; "popup" or "minibuffer"
(set-option "completion-capf"          #t)       ; enable completion-at-point functions
(set-option "completion-auto"          #t)       ; pop up while typing
(set-option "completion-auto-prefix"   1)        ; min chars before auto-popup
(set-option "completion-max-rows"      10)
(set-option "completion-show-detail"   #t)       ; signature/type beside name
(set-option "completion-show-kind"     #t)       ; kind tag (fn, var, kw, …)
(set-option "completion-trigger-chars" ".")      ; per-mode extra trigger chars

;; Cursor
(set-option "cursor-style"          "auto") ; "auto" | "bar" | "block"
(set-option "cursor-width"          2)      ; bar width in px
(set-option "cursor-blink"          #t)     ; blink the cursor while idle
(set-option "cursor-blink-interval" 530)    ; blink interval in ms
(set-option "cursor-visible"        #t)     ; per-mode cursor visibility

;; Editing & indentation
(set-option "electric-indent" #t)   ; RET keeps/structures indent, TAB reindents
(set-option "indent-after"    "")   ; per-mode trailing tokens that increase indent
(set-option "align-after"     "")   ; per-mode trailing tokens that align continuation lines
(set-option "word-wrap"       #t)   ; soft-wrap long lines (per-mode)
(set-option "hl-line"         #f)   ; highlight the current line (per-mode)
;; show-paren: on by default for code, off for markdown / toml / plain text.
;; Per-major-mode, so re-enable (or disable) it per language:
(set-option "show-paren:markdown" #t)

;; Gutter & chrome
(set-option "line-numbers"        #t)     ; per-mode line numbers
(set-option "diagnostics-gutter"  #t)     ; LSP severity dots in the gutter
(set-option "magit-gutter"        #t)     ; git diff bars in the gutter
(set-option "magit-gutter-width"  2)      ; git gutter bar width in px
(set-option "magit-gutter-deleted" #t)    ; show deleted-line markers in the git gutter
(set-option "scroll-bar"          #t)
(set-option "mode-line-position"  "top")  ; "top" (responsive per-pane header) or "bottom" (classic mode line); customize via *mode-line-format*
(set-option "buffer-bevel"        #f)     ; beveled/floating cards for buffers, Helm, and minibuffer panels (M-x buffer-bevel-mode)
(set-option "liquid-glass"        #t)     ; translucent glass chrome & frosted floating overlays
;; (set-option "title-bar-opacity" 0.8)   ; title-bar & outer chrome opacity (0.0–1.0, or #f / "auto" for platform default)
(set-option "split-action"        "term") ; header split action: "term", "same", "new", "scratch", or command
(set-option "divider-width"       1)      ; minimum width (px) of the draggable gap between splits
(set-option "winner-mode"         #t)     ; record window layout history (C-c left / C-c right)
(set-option "show-welcome-screen"       #t)         ; show the welcome screen on empty launch
(set-option "startup-buffer"            "empty")    ; default buffer for new tabs/buffers & startup when welcome is off: "empty", "terminal", "prose", or "scratch"
(set-option "restore-last-opened-files" #f)         ; reopen previous session's files & layout on launch

;; Terminal — see Terminal
(set-option "terminal-passthrough-keys"  "alt-x alt-:")    ; chords a live terminal hands to the editor
(set-option "terminal-shell"             "")               ; "" = OS default ($SHELL); e.g. "/bin/zsh"
(set-option "terminal-login-shell"       #t)               ; launch the shell as a login shell (-l on Unix)
(set-option "terminal-term"              "xterm-256color") ; TERM environment variable
(set-option "terminal-scrollback"        10000)            ; scrollback history lines (0..1000000)
(set-option "terminal-cursor-style"      "block")          ; "block" | "bar" | "underline"
(set-option "terminal-bold-is-bright"    #f)               ; map bold ANSI 0..7 colors to bright 8..15
(set-option "terminal-shell-integration" #t)               ; auto-inject OSC 7 + OSC 133 for zsh/bash/fish
(set-option "terminal-clipboard-policy"  "write-only")     ; OSC 52: "write-only" | "allow" | "deny"
(set-option "terminal-prompt-gutter"     #f)               ; optional OSC 133 prompt status bars in the left gutter

;; Files on disk & updates
(set-option "auto-revert"       #f) ; re-read a buffer when its file changes on disk
(set-option "make-backup-files" #t) ; copy a file aside before its first save
(set-option "backup-directory"  "") ; "" = backups/ in ~/.config/macros
(set-option "create-lockfiles"  #f) ; .#file locks while a buffer has unsaved changes
(set-option "auto-update"       #t) ; daily update check on launch (see Updates)

;; LSP — see Language servers (LSP)
(set-option "lsp-log-on-start" #f)  ; pop open *lsp-log* when a server starts

;; Helm selection UI — see Helm
(set-option "helm-fuzzy"        #t)  ; fuzzy (nucleo) vs substring matching
(set-option "helm-height"       0.5) ; fraction of the window height
(set-option "helm-bevel-top"    1)   ; Helm panel bevel edge widths (px)
(set-option "helm-bevel-right"  0)
(set-option "helm-bevel-bottom" 0)
(set-option "helm-bevel-left"   0)

;; MCP server for AI-assisted debugging — off by default; see MCP server
(set-option "mcp-server"       #f)
(set-option "mcp-server-port"  7811)
(set-option "mcp-server-token" "")  ; empty = auto-generated 256-bit token

;; Edit server for `macros --client` / $EDITOR — on by default; see Edit server
(set-option "server" #t)

;; Buffer multiplexer — see Buffer multiplexer
(set-option "multiplexer-transport"              "tailscale") ; "tailscale" | "local-https"
(set-option "multiplexer-hostname"               "")
(set-option "multiplexer-control-url"            "https://controlplane.tailscale.com")
(set-option "multiplexer-ephemeral"              #f)
(set-option "multiplexer-auth-policy"            "owner-only") ; "owner-only" | "tailnet-allowlist" | "token"
(set-option "multiplexer-terminal-resize-policy" "active")     ; "active" | "smallest" | "host"
(set-option "multiplexer-local-https-port"       7820)
(set-option "multiplexer-exclude-patterns"       "")
(set-option "multiplexer-auto-start"             #f)
(set-option "multiplexer-auto-reconnect"         #f)
```

### Reading an option

Read an option back from Scheme with `(get-option "name")`. It returns the current value as a native boolean / number / string, or `#f` if the option isn't set:

```scheme
(when (get-option "completion-auto")
  (message "auto-completion is on"))
```

### Secrets as option values

Don't write passwords or tokens into `init.scm`. Set the option to a **reference** into the encrypted [secrets store](/docs/secrets) instead:

```scheme
(set-option "psql-url" (secret-get "psql-url-1" "alice"))
```

Only the reference is stored. `get-option` returns the real value once the store has it (`#f` until then), and the first command that needs it asks for it, masked, and offers to save it. Nothing prompts at startup. See [Secrets in your config](/docs/secrets#secrets-in-your-config).

### Per-mode options

Append `:mode-name` to scope an option to one major mode. For example, the dired sidebar turns its line-number gutter off:

```scheme
(set-option "line-numbers:dired-sidebar-mode" #f)
```

For code buffers the mode name is the **language id** (`ocaml`, `rust`, `tsx`, …, the same id used by `lsp-language` and syntax highlighting), so `:mode` doubles as a per-language override. Several editor defaults use this:

```scheme
;; Indent step per language — one structural level is this many columns.
;; The bundled config ships each language's convention (OCaml/Ruby → 2,
;; Rust/Python → 4, …) so live editing matches its formatter; override freely:
(set-option "tab-width:ocaml" 2)   ; vs the global "tab-width" (default 4)

;; Extra completion trigger characters, added to whatever the language server
;; advertises — "." is the built-in default for every language, so member
;; access auto-opens completion even when the server lists none (ocamllsp
;; doesn't advertise "."). Set "" to rely on server-advertised triggers only.
(set-option "completion-trigger-chars:rust" ".:")
```

The bundled defaults live in `scheme/indent.scm` and `scheme/completion.scm`; because your `init.scm` loads last, any `(set-option …)` there wins. The full per-language indent set — including the trailing-token rules (`indent-after` / `align-after`) — is covered under [Auto-indentation](/docs/languages#auto-indentation-indent-query).

## Watching the filesystem

Macros watches the filesystem so the editor stays in sync with changes made outside it (a `git checkout`, a code formatter, a build step, another editor).

**Auto-revert** is opt-in (Emacs `global-auto-revert-mode`). Turn it on with:

```scheme
(set-option "auto-revert" #t)
```

When a file you're visiting changes on disk and the buffer has **no unsaved edits**, Macros re-reads it automatically, keeping point where it was. A buffer with unsaved changes is **never** clobbered — instead you get a one-line warning, and you can reconcile with `M-x revert-buffer` (`:e!`) when ready. Macros' own saves don't trigger a spurious revert (the on-disk text already matches the buffer).

**Live sidebar/dired refresh** is always on — no option needed. While the file tree or a dired buffer is open, creating, renaming, or deleting files in the directories it shows refreshes the view automatically. The refresh never steals focus: if the sidebar is in another pane while you edit, it updates in place and your cursor stays put.

## Backups and lock files

**Backups** are on by default (Emacs `make-backup-files`). The first time you save a file in a session, Macros first copies the file as it was on disk into the backup directory, so a bad save can be undone. Later saves in the same session don't touch the backup. The backups all live in one directory (Emacs `backup-directory-alist`), `backups/` in `~/.config/macros` by default, so your repositories don't fill up with `file~` copies. Each backup is named after the file's whole path with `!` for every `/`. For example, `/home/me/notes.txt` is backed up as `!home!me!notes.txt~`.

```scheme
(set-option "backup-directory" "~/.cache/macros-backups") ; somewhere else
(set-option "make-backup-files" #f)                       ; no backups at all
```

**Lock files** are off by default (Emacs `create-lockfiles`). Turn them on with `(set-option "create-lockfiles" #t)`. Then, while a buffer has unsaved changes to `dir/name`, Macros holds a lock `dir/.#name` (a symlink to `user@host.pid`, the same format Emacs uses), and removes it when you save, revert or kill the buffer. When you visit or start editing a file that another running editor has locked, Macros warns you in the echo area. The other editor can be Emacs or another Macros window. Macros takes over a lock whose process is no longer running.

## Session state

Some state persists across restarts automatically, no configuration required:

- **Cursor position** — when you reopen a file, point jumps back to where you left it (Emacs `save-place-mode`).
- **Recent files** — the recent-files ring survives a restart (Emacs `recentf`).
- **Histories** — minibuffer, search, and <kbd>M-x</kbd> command history, and the kill ring (Emacs `savehist-mode`).
- **Open buffers and windows** *(opt-in, off by default)* — the files you had open, where point was in each, open local terminals in their working directories, the window splits, tab groups, and the current perspective (Emacs `desktop-save-mode`). Enable **Restore Last Opened Files** in **Settings › General**, or set `(set-option "restore-last-opened-files" #t)` / `(desktop-save-mode #t)` in `init.scm`. When enabled and you launch Macros on specific files (from a terminal, with **Open With**, or with `--attach`), you get just those files or the remote session: the saved buffers and windows are neither restored nor overwritten, so they're still there next time you launch normally. You can also manage the saved desktop manually with <kbd>M-x</kbd> `desktop-save`, `desktop-read`, and `desktop-clear`.
- **Projects and perspectives** — recent projects for the welcome screen, and the [perspective](/docs/projects#names-and-persistence) list.
- **Breakpoints** — debugger breakpoints and their conditions.

| File in `~/.config/macros/` | Holds | Written |
|---|---|---|
| `saveplace`, `recentf` | cursor positions, recent files | when you save a file |
| `bookmarks` | named positions (Emacs `bookmark.el`) | when a bookmark is set or removed |
| `savehist`, `desktop` | histories and kill ring, buffers and windows | on quit, and every 5 minutes |
| `projects`, `perspectives` | recent projects, perspectives | when a project is opened or changed |
| `dap-breakpoints` | breakpoints | when breakpoints change |

These always live in `~/.config/macros`, even when `$XDG_CONFIG_HOME` points your `init.scm` somewhere else. From Scheme, `(persistence-directory)` returns the path. To opt out of the histories or opt in to restoring open files and windows, add any of these to `init.scm`:

```scheme
(savehist-mode #f)                          ; don't save or restore histories
(savehist-save-kill-ring #f)                ; keep histories, but never write the kill ring to disk
(savehist-set-max 500)                      ; entries kept per history (default 300)
(set-option "restore-last-opened-files" #t) ; save and restore open files + windows across restarts
(desktop-save-mode #t)                      ; equivalent helper
```

## Turning on modal editing

Macros uses standard Emacs keybindings by default, and offers modal editing in two flavors. For Vim-style modal editing, enable `evil-mode`:

```scheme
(evil-mode)
;; ...and (evil-disable) turns it back off.
```

This is vanilla `evil-mode` — plain Vim keys, no leader. See [Modal editing (evil)](/docs/modal-editing) for the full picture.

Prefer Helix's selection-first model instead? Enable `helix-mode`:

```scheme
(helix-mode)
;; ...and (helix-disable) turns it back off.
```

Motions select, then verbs act on the selection, with first-class multiple selections. See [Modal editing (helix)](/docs/helix). Turn on one or the other, not both.

## A starter init.scm

```scheme
;; ~/.config/macros/init.scm
(load-theme "macros-dark")
(set-option "font-size" 14)

;; A personal binding: jump to definition.
(bind-key "fundamental" "ctrl-c d" 'lsp-find-definition)

;; A command of your own, callable with M-x insert-date.
(define-command (insert-date)
  (insert (call-process "date" '("+%Y-%m-%d"))))
```

Reload by restarting, or evaluate expressions live with <kbd>M-:</kbd> (`eval-expression`). For the full API, see [Scripting with Scheme](/docs/scripting).

For a complete, lived-in config — `evil-mode`, a Spacemacs-style `SPC` leader, custom commands, and per-mode LSP/Org bindings, annotated piece by piece — see [Example config](/docs/example-config).
