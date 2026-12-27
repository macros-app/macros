---
title: Buffer Multiplexer
description: Share live Macros buffers over HTTPS + Tailscale with browser login, QR pairing, owner-only access control, and headless daemon mode.
---

# Buffer Multiplexer

Macros includes a built-in HTTPS + WebSocket buffer multiplexer inspired by Rex. A running Macros session (or headless `macros --serve` daemon) can register its own standalone Tailscale device node in pure Rust—no Go toolchain or external Tailscale daemon required—and expose its buffers over automatic `*.ts.net` HTTPS to any other Macros instance.

All five Macros buffer kinds synchronize live:

| Buffer Kind | What syncs |
| --- | --- |
| **Text** | Operational-transformed byte edits, local tree-sitter highlighting, diagnostics, remote peer cursors, selective per-client undo |
| **Special** (`*magit*`, `*org*`, `*dired*`, `*Help*`) | Rendered text, overlays, faces, icons, gutter dots, inline images (via `/v1/blobs/{sha256}`), remote domain key actions, non-hijacking remote prompts, Magit-style transient popups, and remote Helm pickers |
| **Terminal** | Throttled cell/run snapshots and dirty-row deltas (`TermOutput`) with client-side ANSI theming, cursor shapes, Kitty Graphics images (via `/v1/blobs/{sha256}`), DECCKM + Kitty Keyboard mode sync, mouse & focus reporting, per-client scrollback & `Cmd+F` search, selection/copy, OSC 52 clipboard forwarding, OSC 7 CWD & OSC 133 prompt navigation, Cmd+Click remote links, Mode 2004 bracketed paste (`TermPaste`), drag-and-drop / clipboard-image uploads (`POST /v1/uploads`), and on-demand remote terminal spawning (`SpawnTerminal`) |
| **Grid** (`.csv`, `.xlsx`) | Viewport cell windows, live host-side formula recalculation (`=SUM(...)`, etc.), formatting, sorting, sheet mutations |
| **Hex** | Byte-level edits (`Overwrite`, `Insert`, `Delete`) and ranged binary pagination via `/v1/buffers/{id}/bytes` |

## Quick Start (`M-x multiplexer`)

Open the interactive Magit-style dashboard with **`M-x multiplexer`**:

- **`s`** — Start hosting (Tailscale device via browser login, or Local HTTPS)
- **`x`** — Stop hosting
- **`t`** — Toggle transport between `tailscale` and `local-https`
- **`o`** — Re-open the Tailscale browser approval URL (or Admin DNS page)
- **`p`** — Generate a 5-minute single-use pairing code and render a **crisp inline PNG QR code** right inside `*multiplexer*`
- **`y`** — Copy the `macros+pair://...` URI to the clipboard
- **`r`** — Revoke the active pairing code
- **`R`** — Revoke the persistent paired-device token on the current line (under **Paired Devices**; also `(multiplexer-host-revoke-token id)`)
- **`a`** — Attach or pair to a remote host (accepts `https://...` with optional bearer token, or `macros+pair://...`)
- **`RET`** — On a connected host, browse its remote buffers; on a saved host, reconnect
- **`f`** — Toggle **Remote-Focused Mode** for the host on the current line (or any connected host)
- **`T`** — Spawn a new remote terminal on the connected host on the current line (or run `M-x multiplexer-term` / `M-x term` in Remote-Focused Mode)
- **`d` / `D`** — Disconnect from / forget the remote host on the current line
- **`A`** — Cycle access policy (`owner-only`, `tailnet-allowlist`, `token`)
- **`L`** — Edit the Tailnet allowlist CSV (`alice@example.com,bob@example.com:ro`)
- **`S` / `H`** — Explicitly share or hide a buffer from multiplexer
- **`K`** — Kick the connected client on the current line
- **`c` / `?`** — Open the Magit-style transient menu
- **`g` / `q`** — Refresh / close `*multiplexer*`

You can also start/stop hosting, configure auto-start and auto-reconnect, manage saved remote hosts, and inspect or revoke **Paired Devices** in **Settings › Server** (<kbd>Cmd-,</kbd> / <kbd>Ctrl-,</kbd>).

## Remote Buffer Naming (`host:name`) & Remote-Focused Mode

Once connected to one or more remote hosts, remote buffers appear with a **`host:name`** prefix (for example `workstation:main.rs`, `workstation:*magit*`, `workstation:*terminal*`):

- **Hybrid mode (default after `M-x multiplexer` attach)**: work seamlessly across local and remote buffers. **`C-x b` (`list-buffers` / `helm-buffers`)** displays your local `Buffers` source plus a **`Remote: <host>`** source for each connected host, with dimmed kind annotations (`text`, `special`, `term`, `grid`, `hex`).
- **Remote-Focused Mode (default on `macros --attach`, toggleable anytime)**: press **`f`** in `*multiplexer*` or `*Ibuffer*`, press **`c` → `f`** in the multiplexer menu, or run **`M-x multiplexer-toggle-focus`** / **`M-x multiplexer-unfocus`** anywhere:
  - A green **`[multiplexer:<host>]`** badge appears on the modeline.
  - **`C-x b`** prioritizes the focused host's buffers at the top (local buffers stay accessible below).
  - **`C-x C-b` (`ibuffer`)** shows a clean view of the focused host's buffers.
  - **`C-x C-f` / `C-x f`** opens files directly on the focused remote host (and also targets a remote host implicitly when called from a `host:name` buffer).
  - Launching with `macros --attach` skips local desktop restore/save so remote sessions don't clobber your local workspace, automatically enters remote-focused mode, and opens the first shared remote buffer.
- Editing a remote buffer never disturbs the host user's active buffer, cursor, or pane focus.

## Security, Persistent Pairing & Tailscale Access Control

- **Owner-only by default (`multiplexer-auth-policy = "owner-only"`)**: Once you approve the Macros device via Tailscale browser login, only devices logged into **your own Tailscale account** (`Peer.User == SelfNode.User`) can connect.
- **Persistent paired-device tokens (`tokens.json`)**: Pairing via QR / `macros+pair://` mints a unique per-device bearer token and stores only its **SHA-256 hash** and metadata (`id`, `device_name`, `level`, `created_at`, `last_seen`) in `<state_dir>/multiplexer/tokens.json` (atomic `0600` writes), so paired devices stay paired across host restarts without re-pairing. Revoke any device individually with **`R`** in `*multiplexer*` or in **Settings › Server**.
- **Persistent Local HTTPS identity**: In `local-https` mode, the host generates and persists a self-signed ECDSA P-256 certificate and key in `<state_dir>/multiplexer/local-https.{crt,key}` so its SHA-256 fingerprint stays stable across restarts (pass `--ephemeral` for an in-memory certificate).
- **Fail-closed for `tagged-devices`**: If a node is registered with a `tag:...` auth key (where Tailscale assigns the shared `tagged-devices` pseudo-user), `owner-only` refuses all Tailnet connections until you configure an explicit `tailnet-allowlist` or bearer `token`.
- **Browser origin protection**: Cross-origin browser requests (`Origin` / `Sec-Fetch-Site` headers) are rejected with `403 Forbidden` to prevent CSWSH/CSRF against ambient tailnet peer auth.
- **Sensitive buffers are excluded by default**: Buffers matching `*authinfo*`, `*secret*`, `*token*`, `*credential*`, `mcp-token`, `*gpg*`, `*.gpg`, `.env*`, `*.env`, `*.env.*`, `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`, `*mcp-server*`, and `*multiplexer*` are never listed or served unless explicitly shared via `M-x multiplexer-share-buffer`.

## CLI & Headless Daemon Mode

The headless `macros --serve` daemon runs with no GUI, X11, or Wayland required, and serves text buffers, hex buffers, live spreadsheets (`.csv`, `.tsv`, `.tab`, `.psv`, `.xlsx` via `crates/sheets` with live formula recalculation and atomic save), and live PTY terminals (`--shell`, backed by `rustty`).

```bash
# Launch GUI in remote-focused mode and pair/connect to a remote host
macros --attach "macros+pair://macros-workstation.tailnet.ts.net?code=K7M4-Q9PX"

# Override Tailscale device name or register an ephemeral node for this launch
macros --multiplexer-name devbox --multiplexer-ephemeral

# List remote buffers in host:name format from the terminal (--token / --fingerprint optional)
macros --multiplexer-list workstation

# Run a headless Macros buffer multiplexer daemon (no GUI / X11 / Wayland needed)
macros --serve --tailscale --name buildbox --shell src/main.rs
macros --serve --local-https --port 7820 --resize-policy smallest notes.md budget.xlsx
```

Additional `--serve` flags include `--shell` (alias `--term`), `--resize-policy <active|smallest|host>`, `--bind <ip>`, `--auth-key <tskey>` (or `MACROS_TAILSCALE_AUTHKEY` / `TS_AUTHKEY`), `--token <token>`, and `--ephemeral`. `--multiplexer-attach` is an alias for `--attach`.

## Reusable Rust Crates

The operational-transform engine, wire protocol, pure-Rust Tailscale transport, terminal core, spreadsheet engine, and R7RS Scheme runtime (`crates/scheme`) live in standalone workspace crates (zero GPUI/tree-sitter dependencies) that other Rust or mobile/UniFFI projects can depend on directly:

- `crates/byte-ot` — 1D byte-range operational transformation, cursor shifting, bounded revision ring, and selective undo.
- `crates/multiplexer-protocol` — Versioned HTTPS + WebSocket wire types (`ClientMsg`, `ServerMsg`, `SessionInfo`, `BufferSummary`), binary framing, raw deflate codec, and `macros+pair://` URI parser.
- `crates/tailnet` — Pure-Rust Tailscale userspace node (TS2021 Noise, WireGuard, DERP, `smoltcp` TCP/IP, Let's Encrypt DNS-01 ACME `*.ts.net` certs).
- `crates/rustty` — Pure-Rust VT500 / xterm / Kitty terminal emulator with PTY management, scrollback reflow, and shell integration.
- `crates/sheets` — Spreadsheet model, Excel-compatible formula engine, and `.csv`/`.xlsx` I/O.

## Configuration Options (`init.scm`)

Settings changed in `*multiplexer*` or **Settings › Server** persist automatically under `<state_dir>/multiplexer/` (`config.json`, `hosts.json`, `tokens.json`, and `local-https.{crt,key}`, all atomic `0600` writes). Explicit `(set-option ...)` calls in `init.scm` override saved values:

```scheme
(set-option "multiplexer-transport" "tailscale")                      ; "tailscale" or "local-https"
(set-option "multiplexer-hostname" "macros-workstation")              ; Tailscale device name
(set-option "multiplexer-control-url" "https://controlplane.tailscale.com") ; or your Headscale URL
(set-option "multiplexer-ephemeral" #f)                               ; ephemeral Tailscale device
(set-option "multiplexer-auth-policy" "owner-only")                   ; "owner-only" | "tailnet-allowlist" | "token"
(set-option "multiplexer-terminal-resize-policy" "active")            ; "active" | "smallest" | "host"
(set-option "multiplexer-local-https-port" 7820)                      ; port for local-https mode
(set-option "multiplexer-exclude-patterns" "*.secret")                ; extra glob exclusions
(set-option "multiplexer-auto-start" #f)                              ; auto-start hosting on launch
(set-option "multiplexer-auto-reconnect" #f)                          ; auto-reconnect saved hosts on launch
```
