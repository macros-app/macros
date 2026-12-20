---
title: Buffer Multiplexer (mux)
description: Share live Macros buffers over HTTPS + Tailscale with browser login, QR pairing, owner-only access control, and headless daemon mode.
---

# Buffer Multiplexer (`mux`)

Macros includes a built-in HTTPS + WebSocket buffer multiplexer inspired by Rex. A running Macros session (or headless `macros --serve` daemon) can register its own standalone Tailscale device node in pure Rust—no Go toolchain or external Tailscale daemon required—and expose its buffers over automatic `*.ts.net` HTTPS to any other Macros instance.

All five Macros buffer kinds synchronize live:

| Buffer Kind | What syncs |
| --- | --- |
| **Text** | Operational-transformed byte edits, local tree-sitter highlighting, diagnostics, remote peer cursors, selective per-client undo |
| **Special** (`*magit*`, `*org*`, `*dired*`, `*Help*`) | Rendered text, overlays, faces, icons, gutter dots, inline images (via `/v1/blobs/{sha256}`), remote domain key actions, non-hijacking remote prompts |
| **Terminal** | Throttled cell/run snapshots and dirty-row deltas (`TermOutput`), raw binary keystroke forwarding, configurable resize policy |
| **Grid** (`.csv`, `.xlsx`) | Viewport cell windows, live host-side formula recalculation (`=SUM(...)`, etc.), formatting, sorting, sheet mutations |
| **Hex** | Byte-level edits (`Overwrite`, `Insert`, `Delete`) and ranged binary pagination via `/v1/buffers/{id}/bytes` |

## Quick Start (`M-x mux`)

Open the interactive Magit-style dashboard with **`M-x mux`**:

- **`s`** — Start hosting (Tailscale device via browser login, or Local HTTPS)
- **`x`** — Stop hosting
- **`t`** — Toggle transport between `tailscale` and `local-https`
- **`o`** — Re-open the Tailscale browser approval URL (or Admin DNS page)
- **`p`** — Generate a 5-minute single-use pairing code and render a **crisp inline PNG QR code** right inside `*mux*`
- **`y`** — Copy the `macros+pair://...` URI to the clipboard
- **`r`** — Revoke the active pairing code
- **`a`** — Attach or pair to a remote host (accepts `https://...` with optional bearer token, or `macros+pair://...`)
- **`RET`** — On a connected host, browse its remote buffers; on a saved host, reconnect
- **`d` / `D`** — Disconnect from / forget the remote host on the current line
- **`A`** — Cycle access policy (`owner-only`, `tailnet-allowlist`, `token`)
- **`L`** — Edit the Tailnet allowlist CSV (`alice@example.com,bob@example.com:ro`)
- **`S` / `H`** — Explicitly share or hide a buffer from mux
- **`k`** — Kick the connected client on the current line
- **`c` / `?`** — Open the Magit-style transient menu
- **`g` / `q`** — Refresh / close `*mux*`

## Remote Buffer Naming (`host:name`)

Once connected to one or more remote hosts, remote buffers appear with a **`host:name`** prefix (for example `workstation:main.rs`, `workstation:*magit*`, `workstation:*terminal*`):

- **`C-x b` (`list-buffers` / `helm-buffers`)** displays your local `Buffers` source plus a **`Remote: <host>`** source for each connected host, with dimmed kind annotations (`text`, `special`, `term`, `grid`, `hex`).
- **`C-x C-b` (`ibuffer`)** classifies remote buffers as `remote (<host>)`.
- Editing a remote buffer never disturbs the host user's active buffer, cursor, or pane focus.

## Security & Tailscale Access Control

- **Owner-only by default (`mux-auth-policy = "owner-only"`)**: Once you approve the Macros device via Tailscale browser login, only devices logged into **your own Tailscale account** (`Peer.User == SelfNode.User`) can connect.
- **Fail-closed for `tagged-devices`**: If a node is registered with a `tag:...` auth key (where Tailscale assigns the shared `tagged-devices` pseudo-user), `owner-only` refuses all Tailnet connections until you configure an explicit `tailnet-allowlist` or bearer `token`.
- **Sensitive buffers are excluded by default**: Buffers matching `*authinfo*`, `*secrets*`, `.env*`, `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`, and `*gpg*` are never listed or served unless explicitly shared via `M-x mux-share-buffer`.

## CLI & Headless Daemon Mode

```bash
# Launch GUI and immediately pair/connect to a remote host
macros --attach "macros+pair://macros-workstation.tailnet.ts.net?code=K7M4-Q9PX"

# List remote buffers in host:name format from the terminal
macros --mux-list workstation

# Run a headless Macros buffer multiplexer daemon (no GUI / X11 / Wayland needed)
macros --serve --tailscale --name buildbox src/main.rs
macros --serve --local-https --port 7820 notes.md
```

## Configuration Options (`init.scm`)

Settings changed in `*mux*` persist automatically to `<state_dir>/mux/config.json` and `<state_dir>/mux/hosts.json` (atomic `0600` writes). Explicit `(set-option ...)` calls in `init.scm` override saved values:

```scheme
(set-option "mux-transport" "tailscale")                      ; "tailscale" or "local-https"
(set-option "mux-hostname" "macros-workstation")              ; Tailscale device name
(set-option "mux-control-url" "https://controlplane.tailscale.com") ; or your Headscale URL
(set-option "mux-ephemeral" #f)                               ; ephemeral Tailscale device
(set-option "mux-auth-policy" "owner-only")                   ; "owner-only" | "tailnet-allowlist" | "token"
(set-option "mux-terminal-resize-policy" "active")            ; "active" | "smallest" | "host"
(set-option "mux-local-https-port" 7820)                      ; port for local-https mode
(set-option "mux-exclude-patterns" "*.secret")                ; extra glob exclusions
```
