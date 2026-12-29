---
title: Edit server
description: Open files in the running editor from a terminal with macros --client, and use Macros as $EDITOR for git commit.
---

# Edit server

A running Macros listens for files to open, like Emacs's `server-start`.

By default, launching `macros` from a terminal when Macros is already running automatically hands off to that running instance instead of starting a second editor:

- `macros notes.md` opens `notes.md` in the running editor and returns immediately (pass `-w` / `--wait` to block until <kbd>C-x #</kbd>).
- `macros` with no arguments focuses the running editor and opens a new workspace tab group rooted at your shell's working directory (or opens a new buffer in the current tab group when run inside an embedded Macros terminal).

`macros --client` is the explicit `emacsclient`-style interface that **waits by default** until you finish editing with <kbd>C-x #</kbd>:

```sh
macros --client notes.md            # open, and wait until you're done with it
macros --client -n +42 src/main.rs  # open at line 42 and return at once
macros --client -n +42:7 a.rs b.rs  # line 42, column 7 of a.rs; b.rs as is
```

## Starting a separate instance (bypassing handoff)

To skip single-instance handoff and launch a fresh Macros GUI process alongside an already-running instance, pass `-N`, `--new-window`, or `--standalone` — or set the `MACROS_NO_HANDOFF=1` environment variable:

```sh
macros --new-window                 # also -N or --standalone
MACROS_NO_HANDOFF=1 macros
```

This is especially useful when hacking on Macros itself with `cargo run` while another Macros window is already open:

```sh
MACROS_NO_HANDOFF=1 cargo run
# or
cargo run -- --new-window
```

Any non-empty or empty value for `MACROS_NO_HANDOFF` disables handoff (Macros checks whether the variable is present in the environment).

## Using it as `$EDITOR`

```sh
export EDITOR="macros --client"
```

`git commit` (or `crontab -e`, `kubectl edit`, …) now opens the message in your running Macros and waits. Write the message, then press <kbd>C-x #</kbd>: Macros saves the buffer, closes it (unless it was already open before the client asked), and tells the client it's done, so git carries on. If the client sent several files, it waits until you've pressed <kbd>C-x #</kbd> in each; after each one Macros switches to the next file still being waited on. Killing a client's buffer with <kbd>C-x k</kbd> also releases it.

On macOS the `macros` program is inside the app bundle: use `/Applications/Macros.app/Contents/MacOS/macros --client`, or link it onto your `PATH`.

## Options

| Flag | Meaning |
|---|---|
| `--wait`, `-w` | Wait until every file is finished with <kbd>C-x #</kbd>. The default, as with `emacsclient`. |
| `-n`, `--no-wait` | Return as soon as the files are open. |
| `+LINE` / `+LINE:COLUMN` | Put point at that line (and column) of the next file. Both count from 1. |
| `-a CMD`, `--alternate-editor=CMD`, `--alternate-editor CMD` | Run `CMD FILE…` when no Macros is serving. `$ALTERNATE_EDITOR` works too. |
| `--` | Everything after it is a file name, even if it starts with `-` or `+`. |

When no Macros is running (or its server is off), the client starts Macros on the files instead, or runs the alternate editor (in fallback mode only file paths are forwarded, not `+LINE[:COLUMN]`). With `--wait` — or whenever an alternate editor is used — it waits for that editor to exit, so `$EDITOR` keeps working either way.

## The server

The server is **on by default**. It accepts connections only from your user account, and without it `macros --client` would open a second editor every time. Turn it off in `init.scm`:

```scheme
(set-option "server" #f)
```

or for this session with <kbd>M-x</kbd> `server-stop`; <kbd>M-x</kbd> `server-start` turns it back on. When you run several Macros at once, the first one serves and the others don't.

How it listens:

- **macOS and Linux:** a Unix socket named `server` in `$XDG_RUNTIME_DIR/macros/`, or, when that isn't set, in `macros-<uid>/` in your temp directory (`$TMPDIR` on macOS). The directory is mode `0700` and the socket `0600`, so only you can connect. Macros refuses a directory that another user owns.
- **Windows:** a random port on `127.0.0.1`. Macros writes its address and a fresh random token to `%LOCALAPPDATA%\macros\server`, and refuses any request without that token. The file is protected by your profile folder's permissions.

A socket left behind by a Macros that crashed is detected and replaced on the next start.

| Key / command | What it does |
|---|---|
| <kbd>C-x #</kbd> `server-edit` | Save this client buffer, release the client, move to the next client buffer |
| `server-start` | Turn the server on (sets the `server` option) |
| `server-stop` | Turn it off |
