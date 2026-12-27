---
title: Terminal
description: A full VT/ANSI terminal emulator embedded in a buffer, powered by rustty with shell integration, Kitty graphics, hyperlinks, and scrollback search.
---

# Terminal

Macros embeds a real terminal emulator backed by **`rustty`**, Macros's pure-Rust VT500 / xterm / Ghostty-inspired terminal engine. Unlike the line-oriented [shell](/docs/shell-and-compile#shell), this is a full ANSI/VT terminal — curses apps, REPLs, `vim`, `htop`, truecolor, SGR underline styles, Kitty Keyboard & Graphics protocols, Mode 2026 synchronized output, Mode 2004 bracketed paste, and soft-wrap reflow on resize all work.

## Opening a terminal

When Macros launches with no files and no restored desktop session (including new <kbd>Cmd-N</kbd> windows), it opens straight into a terminal buffer by default. To start on the welcome screen or `*scratch*` instead, change **Startup Buffer** in **Settings › General** (<kbd>Cmd-,</kbd> / <kbd>Ctrl-,</kbd>) or set `startup-buffer` in your `init.scm`:

```scheme
(set-option "startup-buffer" "welcome")  ; or "scratch"
```

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-t</kbd> | `term` | Open a terminal running your login shell in the active project directory |
| | `ansi-term` | Alias for `term` |
| | `term-run` | Open a terminal running a command line (splits program and arguments on spaces, e.g. `htop -d 5`) |

`term` (and `ansi-term`) launches your login shell in a read-only `term-mode` buffer rooted at the active project directory. `term-run` prompts for a command line and runs that instead.

## Keys go to the shell

While a terminal buffer is focused, **almost every key is sent straight to the shell** — including <kbd>C-c</kbd>, <kbd>C-r</kbd>, the arrow keys, and <kbd>Tab</kbd>. The mouse wheel scrolls the terminal's 10,000-line scrollback.

The exceptions that stay with the editor so window, buffer, and command shortcuts still work:

| Key | Action |
| --- | --- |
| <kbd>C-x …</kbd> | Editor `C-x` prefix chords (`C-x o`, `C-x k`, `C-x 2`, `C-x 3`, `C-x b`, `C-x C-f`, …) |
| <kbd>Cmd-…</kbd> | macOS Command chords (clipboard, new window, Settings, prompt navigation, scrollback search) |
| <kbd>M-x</kbd> | Run any editor command (via `terminal-passthrough-keys`) |
| <kbd>M-:</kbd> | Evaluate a Steel expression (via `terminal-passthrough-keys`) |

Two more ways out of the shell:

- **The alt leader.** Under evil-mode, <kbd>M-SPC</kbd> starts any chord you bound with `evil-leader-set` — <kbd>M-SPC n o</kbd> runs your <kbd>SPC n o</kbd>. See [Modal editing](/docs/modal-editing).
- **Pass-through keys.** `terminal-passthrough-keys` defaults to `"alt-x alt-:"`. Customize it to add more chords (or set it to `""` to send <kbd>M-x</kbd> and <kbd>M-:</kbd> to the shell as well):

```scheme
(set-option "terminal-passthrough-keys" "alt-x alt-: alt-o ctrl-]")
(define-key "fundamental" "alt-o" 'other-window)
```

## Shell integration (OSC 7 & OSC 133)

Macros ships **zero-config shell integration** for **`zsh`**, **`bash`**, and **`fish`**, enabled by default (`terminal-shell-integration`). It injects temporary shim hooks when spawning your shell — without editing your dotfiles — to emit `OSC 7` (current working directory) and `OSC 133` (semantic prompt boundaries and command exit status):

- **Live working directory (`OSC 7`).** As you `cd` in the terminal, Macros tracks the directory automatically. `(buffer-directory)`, <kbd>C-x C-f</kbd>, <kbd>C-x g</kbd> (Magit), `grep`, shell commands, and the mode-line project/git-branch indicator all follow the terminal's current directory, and **`terminal-cwd-hook`** fires with the new path whenever it changes. For [multiplexed](/docs/multiplexer) remote terminals, <kbd>C-x g</kbd> opens Magit on the remote host (`host:*magit*`) for the remote terminal's current git repository without disturbing the host's active window.
- **Semantic prompt navigation (`OSC 133`).** Jump between commands or copy the last command's output with the shortcuts below. (An optional left-gutter status bar per prompt can be enabled via `(set-option "terminal-prompt-gutter" #t)` — off by default.)

| Key | Command | Action |
| --- | --- | --- |
| <kbd>Cmd-Up</kbd> | `term-prev-prompt` | Jump to the previous command prompt |
| <kbd>Cmd-Down</kbd> | `term-next-prompt` | Jump to the next command prompt |
| <kbd>Shift-Cmd-C</kbd> | `term-copy-last-output` | Copy the output of the last command to the clipboard |

## Scrollback search

Press <kbd>Cmd-F</kbd> (or run <kbd>M-x</kbd> `term-search`) to run a smart-case incremental search across the terminal's 10,000-line scrollback and live screen:

- <kbd>C-s</kbd> / <kbd>C-n</kbd> — next match
- <kbd>C-r</kbd> / <kbd>C-p</kbd> — previous match
- <kbd>Enter</kbd> — accept and stay scrolled at the match
- <kbd>C-g</kbd> — cancel and restore the previous viewport

## Hyperlinks, file paths & Kitty graphics

- **Clickable links & file paths.** Hold <kbd>Cmd</kbd> (macOS) or <kbd>Ctrl</kbd> (Linux and Windows) and hover over any `OSC 8` hyperlink (drawn with a dotted underline by default), auto-detected URL, or `file:line[:col]` compiler/grep reference to preview it in the echo area; **Cmd+Click** / **Ctrl+Click** opens URLs in your browser and opens `file[:line[:col]]` paths directly in Macros at that exact line and column.
- **Kitty Graphics Protocol.** Terminal programs that emit Kitty Graphics images render inline in the terminal grid with z-index layering above or below text.
- **OSC 52 clipboard.** Controlled by `terminal-clipboard-policy` (default `"write-only"`): accepts clipboard writes up to 4 MiB while refusing clipboard reads (`OSC 52;c;?`). Set to `"allow"` to permit both reads and writes, or `"deny"` to disable OSC 52 completely.
- **Drag-and-drop files & clipboard images.** Dragging files or folders onto a running terminal pane inserts their shell-escaped paths into the PTY (respecting Mode 2004 bracketed paste) rather than replacing the terminal with an editor buffer. Pasting a clipboard screenshot/image or copied Finder file (<kbd>Cmd-V</kbd> / <kbd>Ctrl-Shift-V</kbd>) stages the image locally and inserts its path as well. When the pane shows a remote [multiplexer](/docs/multiplexer) terminal, dropped files and pasted clipboard images (up to 16 MiB) are uploaded to the host via `POST /v1/uploads` and staged in a private cache directory, and the resulting host-side paths are pasted into the remote PTY so server-side CLIs can read them directly.
- **Mouse & focus reporting.** Terminal programs that enable xterm/SGR 1006 mouse tracking receive clicks, drags, and scroll-wheel events directly (hold <kbd>Shift</kbd> to force text selection or scrollback instead). Programs enabling Mode 1004 receive focus-in/focus-out notifications when panes or windows gain/lose focus.
- **Rich text attributes.** Supports `Single`, `Double`, `Curly`, `Dotted`, and `Dashed` underlines, SGR 58 underline colors, and strikethrough.

## Options & faces

All terminal settings are exposed as Scheme configuration options via `set-option` / `get-option`:

```scheme
(set-option "terminal-shell"             "")            ; "" = OS default ($SHELL); e.g. "/bin/zsh"
(set-option "terminal-login-shell"       #t)            ; launch the shell as a login shell (-l on Unix)
(set-option "terminal-term"              "xterm-256color") ; TERM environment variable
(set-option "terminal-scrollback"        10000)         ; scrollback history lines (0..1000000)
(set-option "terminal-cursor-style"      "block")       ; "block" | "bar" | "underline"
(set-option "terminal-bold-is-bright"    #f)            ; map bold ANSI 0..7 colors to bright 8..15
(set-option "terminal-shell-integration" #t)            ; auto-inject OSC 7 + OSC 133 for zsh/bash/fish
(set-option "terminal-prompt-gutter"     #f)            ; optional OSC 133 prompt status bars in the left gutter
(set-option "terminal-clipboard-policy"  "write-only")  ; "write-only" | "allow" | "deny"
(set-option "terminal-passthrough-keys"  "alt-x alt-:") ; editor chords kept out of the PTY
```

Themes can style `terminal-foreground`, `terminal-background`, `terminal-selection`, `terminal-color-0` … `terminal-color-15`, `terminal-prompt`, `terminal-prompt-ok`, and `terminal-prompt-error`.

## When the shell exits

By default, exiting the shell (`exit`, <kbd>C-d</kbd>) kills the terminal's buffer. To keep the dead terminal's scrollback around instead, remove the default hook:

```scheme
(remove-hook "terminal-exit-hook" "term-kill-on-exit")
```

A terminal whose program has exited releases the keyboard, so normal editor keys work in the leftover buffer. `terminal-exit-hook` runs with the terminal's buffer name, so you can customize the cleanup — for example, also closing the terminal's window:

```scheme
(define (my-close-dead-terminal name)
  (let ((w (get-buffer-window name)))
    (when (and (>= w 0) (> (length (window-list)) 1))
      (select-window w)
      (delete-window))
    (kill-buffer-named name)))
(remove-hook "terminal-exit-hook" "term-kill-on-exit")
(add-hook "terminal-exit-hook" 'my-close-dead-terminal)
```

## Multiple terminals

Each terminal gets a distinct buffer name, so you can run several at once. Clicking the **split right** or **split down** icon in a terminal buffer's header spawns a fresh terminal in the new split by default (configured via `split-action:term`). To mirror the existing terminal instead, override it in `init.scm`:

```scheme
(set-option "split-action:term" "same")
```

`make-terminal` reuses an existing terminal buffer if the name is already taken, so binding a key to a named terminal gives you a toggle-style "pop to my terminal".

## Customizing

`term` has no global key in Emacs, so Macros picks <kbd>C-c C-t</kbd> as a sensible default — rebind it in your `init.scm` like any other key:

```scheme
(define-key "fundamental" "ctrl-c enter" 'term)
```
