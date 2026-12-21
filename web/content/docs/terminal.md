---
title: Terminal
description: A full VT/ANSI terminal emulator embedded in a buffer.
---

# Terminal

Macros embeds a real terminal emulator (backed by **alacritty**'s VT engine). Unlike the line-oriented [shell](/docs/shell-and-compile#shell), this is a full ANSI/VT terminal — curses apps, REPLs, `vim`, `htop`, and color all work.

## Opening a terminal

When Macros launches with no files and no restored desktop session (including new <kbd>Cmd-N</kbd> windows), it opens straight into a terminal buffer by default. To start on the welcome screen or `*scratch*` instead, set `startup-buffer` in your `init.scm`:

```scheme
(set-option "startup-buffer" "welcome")  ; or "scratch"
```

| Key | Command | Action |
| --- | --- | --- |
| <kbd>C-c C-t</kbd> | `term` | Open a terminal running your login shell |
| | `ansi-term` | Alias for `term` |
| | `term-run` | Open a terminal running a specific program |

`term` (and `ansi-term`) launches your login shell in a read-only `term-mode` buffer. `term-run` prompts for a program and runs that instead.

## Keys go to the shell

While a terminal buffer is focused, **almost every key is sent straight to the shell** — including <kbd>C-c</kbd>, <kbd>C-r</kbd>, the arrow keys, and <kbd>Tab</kbd>. The mouse wheel scrolls the terminal's scrollback.

The exceptions that stay with the editor so window, buffer, and command shortcuts still work:

| Key | Action |
| --- | --- |
| <kbd>C-x o</kbd> | switch to another pane |
| <kbd>C-x k</kbd> | kill the terminal buffer |
| <kbd>C-x 2</kbd> / <kbd>C-x 3</kbd> | split, e.g. to keep code and a terminal side by side |
| <kbd>M-x</kbd> | run any editor command (via `terminal-passthrough-keys`) |
| <kbd>M-:</kbd> | evaluate a Steel expression (via `terminal-passthrough-keys`) |

Two more ways out of the shell:

- **The alt leader.** Under evil-mode, <kbd>M-SPC</kbd> starts any chord you bound with `evil-leader-set` — <kbd>M-SPC n o</kbd> runs your <kbd>SPC n o</kbd>. See [Modal editing](/docs/modal-editing).
- **Pass-through keys.** `terminal-passthrough-keys` defaults to `"alt-x alt-:"`. Customize it to add more chords (or set it to `""` to send <kbd>M-x</kbd> and <kbd>M-:</kbd> to the shell as well):

```scheme
(set-option "terminal-passthrough-keys" "alt-x alt-: alt-o ctrl-]")
(define-key "fundamental" "alt-o" 'other-window)
```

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
