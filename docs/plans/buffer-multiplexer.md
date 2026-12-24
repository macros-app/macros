# Macros Buffer Multiplexer — Architecture & Implementation Plan (Rev 5)

> **Goal:** Bring a [Rex](https://superlogical.com)-style multiplexing architecture to **Macros**: allow a live Macros session to register itself as a dedicated Tailscale device (using a pure-Rust Tailscale userspace stack — no Go toolchain), expose a mutually authenticated **HTTPS + WebSocket** server (`https://<name>.<tailnet>.ts.net`), and multiplex **full read/write buffers** (Text, Special, Terminal, Grid, and Hex) to any connected client — starting with native Macros-to-Macros attachment and cleanly extensible to CLI/agent and browser clients, followed by a headless `macros --serve` daemon mode.
>
> **Implementation note:** The reusable OT engine, wire protocol, and pure-Rust Tailscale userspace node were extracted into standalone workspace crates ([`crates/byte-ot`](../../crates/byte-ot), [`crates/multiplexer-protocol`](../../crates/multiplexer-protocol), and [`crates/tailnet`](../../crates/tailnet)), and clients also support **Remote-Focused Mode** (auto-enabled on `macros --attach`, toggleable anytime via `f` in `*multiplexer*`/`*Ibuffer*` or `M-x multiplexer-toggle-focus`).

---

## 1. Confirmed Design Decisions & Scope

| Dimension | Decision |
|---|---|
| **Tailscale & HTTPS stack** | **Pure-Rust userspace Tailscale stack** (no Go toolchain / no CGO / no `libtailscale`), registering a dedicated standalone Tailscale device node. Plugged behind a `MultiplexerTransport` trait so local/LAN HTTPS (`rustls`) works identically for dev, CI, and non-Tailscale setups. |
| **Session hosting model** | **Phases 1–5:** Live GUI Macros session shares its buffers directly (zero overhead when disabled). **Phase 6:** Extract headless `SessionCore` to support `macros --serve --tailscale` (daemon without GPU/windowing). |
| **Buffer scope (v1)** | **Full read/write sync for all 5 buffer kinds** from v1: Text (`Buffer`), Special (`magit`/`org`/`dired`/`*Help*`), Terminal (`alacritty_terminal`), Grid (`Workbook`/`GridDoc`), and Hex (`HexDoc`). |
| **Primary clients** | **Native Macros-to-Macros client** first (remote buffers render natively in your local GPUI window with local tree-sitter & zero pixel streaming). The versioned HTTPS + WebSocket wire protocol uses clean JSON + binary frames so CLI/agent tools and a future web/mobile UI plug straight in without protocol changes. |

---

## 2. High-Level System Architecture

```mermaid
flowchart LR
    subgraph Host["Host Macros Session (GUI, later Headless Daemon)"]
        ED["Editor (GPUI Foreground)\nactive + buffers[] + terminals{}"]
        BUS["MultiplexerHostState\n(Bounded Pub/Sub + Request Channel)"]
        SRV["MultiplexerServer\n(HTTPS Router + WS Hub)"]
        TLS["rustls 0.23 (ring)\n+ ACME ts.net Certs"]
        TS["Pure-Rust Tailnet Node\n(TS2021 Noise_IK + WireGuard +\nDERP/UDP + smoltcp)"]

        ED <-->|"UnboundedSender<MultiplexerHostRequest>\n+ Document/Terminal/Grid/Hex Events"| BUS
        BUS <--> SRV
        SRV <--> TLS
        TLS <--> TS
    end

    subgraph Tailnet["Tailscale Mesh (WireGuard over DERP / Direct UDP)"]
        URL["https://macros-box.tailnet.ts.net:443"]
    end

    subgraph Client["Remote Macros Client (or CLI / Future Web UI)"]
        CTLS["rustls Client (WebPKI / Pinned FP)\n+ tungstenite WS"]
        CL["MultiplexerClientManager\n(Subscriptions, OT Rebase,\nReconnect Catch-up, Blob/Page Cache)"]
        CED["Local Editor\n(RemoteProxy Docs + RemoteTerm +\nRemoteGridCache + PagedHexCache)"]

        CTLS <--> CL
        CL <--> CED
    end

    TS <--> URL
    URL <--> CTLS
```

### Why This Fits Macros Naturally
Macros already ships key building blocks in [`Cargo.toml`](file:///Users/kylegwinnup/repos/macros/Cargo.toml):
- **`rustls 0.23` (`ring`)** + **`tungstenite 0.30`** (WebSocket framing over any stream — zero crypto-provider clash with existing `ureq` / `src/net/`).
- **Single foreground text funnel:** [`Editor::edit`](file:///Users/kylegwinnup/repos/macros/src/editor/editing.rs#L366) / `apply_tracked_replace`, [`Buffer::tick`](file:///Users/kylegwinnup/repos/macros/src/buffer.rs#L117), and `Buffer::from_rope` O(1) copy-on-write snapshots.
- **Proven off-thread server pattern:** [`src/mcp/`](file:///Users/kylegwinnup/repos/macros/src/mcp/mod.rs) + [`src/editor/mcp.rs`](file:///Users/kylegwinnup/repos/macros/src/editor/mcp.rs) demonstrate background HTTP workers communicating with GPUI via `futures::channel::mpsc::UnboundedSender` + foreground drain task without blocking the UI.
- **Existing advisory locking:** [`src/filelock.rs`](file:///Users/kylegwinnup/repos/macros/src/filelock.rs) can guard persisted Tailnet node keys against two local Macros instances fighting over the same Tailscale device.

---

## 3. Pure-Rust Tailscale Device Registration & HTTPS Transport (`src/multiplexer/transport/`)

All networking sits behind a narrow `MultiplexerTransport` trait with two implementations:
1. **`LocalHttpsTransport`** (Phase 1 — dev, LAN, CI): binds a standard `TcpListener`, serves TLS via `rustls` (self-signed cert with pinned SHA-256 fingerprint or user PEM), and authenticates via Bearer token (`macros+https://<host>:<port>?fp=<sha256>&token=<tok>`).
2. **`TailnetTransport`** (Phase 4 — production): registers Macros as a **dedicated standalone Tailscale device** (independent of any system `tailscaled`), serving valid WebPKI-trusted Let's Encrypt HTTPS on `https://<name>.<tailnet>.ts.net:443`.

```rust
pub trait MultiplexerTransport: Send + Sync + 'static {
    fn status(&self) -> TransportStatus;     // Disconnected | NeedsAuth { url } | ProvisioningCert | Online { fqdn, ip } | Error(String)
    fn accept(&self) -> io::Result<MultiplexerConn>; // Accepted TLS-terminated stream + PeerIdentity
    fn shutdown(&self);
}

pub struct PeerIdentity {
    pub remote_addr: SocketAddr,
    pub tailnet_user: Option<String>,        // resolved via WireGuard Peer AllowedIPs -> MapResponse UserProfiles
    pub tailnet_node: Option<String>,        // e.g. "macbook.tailnet.ts.net"
    pub tailnet_tags: Vec<String>,
    pub auth_method: AuthMethod,             // TailnetWhoIs | BearerToken
}
```

### 3.1 Exact Pure-Rust Tailscale Protocol Architecture

#### Crate Gate (`deny.toml` & `ring`-only TLS)
[`deny.toml`](file:///Users/kylegwinnup/repos/macros/deny.toml) enforces:
- **crates.io only** (`unknown-git = "deny"`, `allow-git = []`)
- **MIT-compatible licenses only** (no GPL/LGPL/AGPL)
- **`yanked = "deny"` and `unmaintained = "workspace"`** (direct deps cannot have RustSec unmaintained advisories!)
- **`ring`-only `rustls`** (never pull `aws-lc-rs`, which panics on ambiguous process-level `CryptoProvider`).

Phase 4 begins with a hard verification spike checking existing pure-Rust crates (e.g. `tailscale` / `tailscale-rs` vs assembling from crates.io primitives: `snow` / `h2` / WireGuard crate — verifying `boringtun` vs `gotatun` against `cargo deny check` — `smoltcp`, `instant-acme` with `ring`).

#### Control Plane (`src/multiplexer/transport/tailnet/control.rs`) — TS2021 Exact Flow
1. **Bootstrap control public key:** `GET https://<control_url>/key?v=<capver>` (e.g. `https://controlplane.tailscale.com/key?v=109` or custom Headscale URL) using `ureq` + `rustls` to retrieve the server's Curve25519 `PublicKey`.
2. **TS2021 Noise upgrade:** Connect TCP to `<control_host>:80` (or TLS `:443` when configured for an HTTPS-fronted Headscale/proxy), send HTTP/1.1 `POST /ts2021` with `Upgrade: tailscale-control-protocol` and the `Noise_IK_25519_ChaChaPoly_BLAKE2s` initial handshake header (`X-Tailscale-Handshake`), upgrade the socket to a length-prefixed Noise encrypted stream, and **run HTTP/2 (`h2`) inside the Noise stream**.
3. **Device registration (`/machine/register`):**
   - Generate persistent Curve25519 `MachineKey`, `NodeKey`, and `DiscoKey` (stored atomically with mode `0600` in `<state_dir>/multiplexer/profiles/<name>/tailnet-state.json`).
   - Send `RegisterRequest { Version, NodeKey, Auth: { AuthKey }, Hostinfo: { Hostname, OS, App: "macros" }, Ephemeral }`.
   - If no authkey was supplied (**default interactive browser login**), the server returns `AuthURL` (`https://login.tailscale.com/a/...`); Macros opens the approval URL in the system browser (via `crate::update::open_url`), displays the `*multiplexer*` setup dashboard with a clickable `[o] Open login URL` fallback + live approval status, and awaits completion of the follow-up register request.
4. **Incremental Netmap state machine (`/machine/map`):**
   - Maintain a persistent HTTP/2 long-poll stream (`MapRequest { Stream: true, ReadOnly: false, ... }`).
   - **Important:** After the initial full `MapResponse`, Tailscale sends **incremental patches** (`PeersChanged`, `PeersRemoved`, `PeersChangedPatch`, `UserProfiles`, `DERPMap`, `DNSConfig`, `Node`). Maintain a stateful `NetmapState` table so `WhoIs` lookups (`peer_ip -> Node -> UserProfile`) and WireGuard peer keys stay accurate across peer churn.

#### Data Plane (`src/multiplexer/transport/tailnet/dataplane.rs`) — WireGuard + DERP + `smoltcp`
```
Client TCP/TLS <-> Tailnet WireGuard ciphertext
  <-> DERP relay (TLS HTTP Upgrade: derp, frame: [32B peer_key][wg_ciphertext])
      [+ optional direct UDP socket + STUN/DISCO hole-punching in Phase 4b]
  <-> Pure-Rust WireGuard engine (encrypt/decrypt IP packets per Peer NodeKey)
  <-> smoltcp virtual NIC (MTU 1280, IPv4 100.x.y.z + IPv6 fd7a:..., listening on :443)
  <-> rustls ServerConnection (ring) -> MultiplexerServer HTTP/WS
```
- **DERP-first reliability & region selection:** Because DERP carries WireGuard-encrypted frames over outbound HTTPS `:443`, shipping DERP first guarantees **100% connectivity behind corporate firewalls and symmetric NATs** with zero UDP hole-punching complexity; STUN/DISCO direct UDP upgrade layers cleanly underneath WireGuard later for lower WAN latency. Probe regions from `MapResponse.DERPMap` in parallel at startup to pick the lowest-latency home DERP (with automatic failover if the primary DERP drops).
- **Dual-stack & sleep/wake resilience:** Bind `smoltcp` `:443` on both the node's IPv4 (`100.x.y.z`) and IPv6 (`fd7a:115c:a1e0::/48`) Tailnet addresses (MTU 1280). Run active keepalives on both the TS2021 `h2` control stream and DERP TLS socket plus monotonic-vs-wall-clock sleep-jump detection so laptop sleep/wake or Wi-Fi switches immediately tear down half-open sockets and reconnect cleanly.
- **Node key expiry handling:** Standard Tailscale devices have a 180-day key expiry unless disabled in admin settings. Detect `NodeKeyExpired` from control responses and transition cleanly to `TransportStatus::NeedsAuth { url }` (alerting `*multiplexer*` and the modeline) instead of spinning in a retry loop.
- **Peer `WhoIs` security:** Every incoming `smoltcp` TCP connection's source IP (`100.x.y.z` / `fd7a:...`) is cryptographically bound by WireGuard's `AllowedIPs` cryptokey routing to a specific `Peer` in `NetmapState`, giving tamper-proof `(tailnet_user, node_name, tags)` identity.

#### Automatic `*.ts.net` HTTPS Certificates (`src/multiplexer/transport/tailnet/acme.rs`)
1. Check `NetmapState.self_node.cert_domains` (populated only when MagicDNS + HTTPS Certificates are enabled in the Tailscale admin console). If empty, surface an actionable error in `*multiplexer*` pointing to `https://login.tailscale.com/admin/dns`.
2. Reuse valid cached cert from `<state_dir>/multiplexer/profiles/<name>/certs/<fqdn>.{pem,key}` (mode `0600`) whenever expiry is > 30 days away.
3. On issue/renew:
   - Use persisted ACME account key (`acme-account.json`, written atomically) against `MULTIPLEXER_ACME_DIRECTORY` (defaults to Let's Encrypt Production; set to Let's Encrypt Staging or local Pebble server in tests/CI).
   - Request a DNS-01 order for `<fqdn>`, call Tailscale's `/machine/set-dns` over the Noise control channel to publish `_acme-challenge.<fqdn>` TXT record, verify propagation, finalize order, and atomically swap the `rustls` `ResolvesServerCert` hot-reloader (zero connection drop on renewal!).
   - Persist a cooldown timestamp on ACME errors so crash-loops can never exhaust Let's Encrypt's 5-duplicate-certs/week rate limit.

#### Single-Host Lock & Ephemeral Sessions
- Acquire an exclusive advisory lock via [`src/filelock.rs`](file:///Users/kylegwinnup/repos/macros/src/filelock.rs) on `<state_dir>/multiplexer/profiles/<name>/tailnet.lock` before starting the Tailnet node so two Macros instances on the same machine can never fight over one node key.
- Support both:
  - **Persistent device (default):** Reuses stored keys across restarts (`macros-<hostname>.<tailnet>.ts.net`) — zero orphan devices in Tailscale admin.
  - **Named / Ephemeral device (`--multiplexer-name <name>` / `--multiplexer-ephemeral`):** Uses a separate profile dir or `Ephemeral: true` in `RegisterRequest` so temporary/parallel sessions auto-expire when closed.

#### Client-Side Connectivity
- **Client machine already runs Tailscale (common case):** OS DNS resolves `<node>.<tailnet>.ts.net` and OS Tailscale routes traffic natively; the Macros client uses plain `rustls` (WebPKI roots) + `tungstenite` with **zero client-side Tailnet code required**.
- **Client machine has no system Tailscale (Phase 4b optional):** Client spins up an ephemeral userspace `TailnetTransport` dialer to reach the host directly.

> [!IMPORTANT]
> **Async runtime isolation:** The Tailnet stack (`h2`, `smoltcp`, `instant-acme`) runs on a dedicated `tokio` runtime confined strictly inside `src/multiplexer/` background threads — never touching GPUI's foreground executor, and gated behind a Cargo feature `multiplexer` (enabled by default).

---

## 4. Multiplexed HTTPS + WebSocket Buffer Protocol (`src/multiplexer/protocol.rs`)

### 4.1 HTTP Endpoints (Port 443)
| Endpoint | Method | Purpose |
|---|---|---|
| `/v1/health` | `GET` | Liveness + protocol version (`multiplexer-v1`) |
| `/v1/session` | `GET` | Host metadata (`session_id`, hostname, Macros version, cwd, capabilities, authenticated peer identity, buffer count) |
| `/v1/buffers` | `GET` | JSON list of shared `BufferSummary` objects (works for CLI/scripts/web discovery) |
| `/v1/buffers/{id}/bytes` | `GET` | `Range: bytes=start-end` raw byte fetch for paged Hex buffers (and raw binary downloads) |
| `/v1/pair/exchange` | `POST` | Exchanges a short-lived (5-min, single-use) pairing code generated in `*multiplexer*` for verified host metadata & client credential/bookmark |
| `/v1/blobs/{sha256}` | `GET` | Content-addressed immutable blob fetch (inline Org/LaTeX images, custom icons) with `Cache-Control: immutable` |
| `/v1/multiplexer` | `GET` (WS Upgrade) | **Primary multiplexed bidirectional channel** (JSON control/delta frames + binary frames for PTY/Hex/Grid bulk data) |

### 4.2 Multiplexed WebSocket Framing
- **JSON text frames** carry control messages, metadata, and structured edits/deltas, tagged by monotonic `buf_id: u64` (stable per host session even across renames).
- **Binary frames** use a 9-byte header `[tag: u8][buf_id: u64 BE][payload...]` for zero-base64-overhead paths:
  - `0x01`: `TermInput` (client → host raw PTY bytes)
  - `0x02`: `HexPageData` / `HexDelta` raw bytes
  - `0x03`: `ZstdCompressedJson` (optional compression for large `TextSnapshot` / `GridSnapshot` frames over WAN/DERP)

```rust
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello { protocol_min: u32, protocol_max: u32, client_name: String, capabilities: Vec<String> },
    ListBuffers,
    Subscribe { buf_id: u64, last_seen_rev: Option<u64>, viewport: Option<ViewportHint> },
    Unsubscribe { buf_id: u64 },
    UpdateViewport { buf_id: u64, viewport: ViewportHint },

    // Buffer-kind write operations
    TextEdit { buf_id: u64, base_rev: u64, client_op_id: u64, edits: Vec<ByteEdit> },
    TextUndo { buf_id: u64, redo: bool },
    SpecialAction { buf_id: u64, action: SpecialInput, point: usize },
    PromptResponse { prompt_id: u64, answer: Option<String> }, // None = C-g cancel
    TermResize { buf_id: u64, cols: u16, rows: u16 },
    GridOp { buf_id: u64, base_rev: u64, client_op_id: u64, op: GridMutation },
    HexEdit { buf_id: u64, base_rev: u64, client_op_id: u64, op: HexMutation },

    // Host-side LSP & workspace navigation (runs against host toolchain & filesystem)
    LspRequest { req_id: u64, buf_id: u64, point: usize, kind: RemoteLspKind }, // Hover | Complete | Definition | References | CodeAction | Rename
    CompletePath { req_id: u64, prefix: String },
    SearchProject { req_id: u64, query: String, root: Option<String> },

    // Session & file actions
    Presence { buf_id: u64, cursor: CursorState },
    SaveBuffer { buf_id: u64 },
    OpenFile { path: String },
    KillBuffer { buf_id: u64 },
    EvalCommand { command: String, args: Vec<String> }, // owner-only ACL
    Ping { seq: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome { protocol: u32, capabilities: Vec<String>, session_id: String, host: String, client_id: u64, policy: PeerPermissions },
    HostShuttingDown { reason: String },
    BufferList { buffers: Vec<BufferSummary> },
    BufferAdded { summary: BufferSummary },
    BufferUpdated { summary: BufferSummary },
    BufferRemoved { buf_id: u64 },

    // Initial attach / resync snapshots (one per buffer kind)
    TextSnapshot { buf_id: u64, rev: u64, text: String, meta: TextMeta, decorations: DecorationState },
    TermSnapshot { buf_id: u64, rev: u64, cols: u16, rows: u16, snapshot: WireTermSnapshot },
    GridSnapshot { buf_id: u64, rev: u64, meta: GridMeta, window: GridViewportData },
    HexSnapshot { buf_id: u64, rev: u64, byte_len: usize, page_offset: usize, bytes_b64: String },

    // Incremental deltas
    TextDelta { buf_id: u64, rev: u64, origin_client: u64, ack_client_op: Option<u64>, edits: Vec<ByteEdit> },
    DecorationsDelta { buf_id: u64, rev: u64, decorations: DecorationState },
    TermOutput { buf_id: u64, rev: u64, title: Option<String>, exited: bool, delta: WireTermDelta },
    GridDelta { buf_id: u64, rev: u64, origin_client: u64, ack_client_op: Option<u64>, delta: GridAppliedDelta },
    HexDelta { buf_id: u64, rev: u64, origin_client: u64, ack_client_op: Option<u64>, op: HexMutation, new_len: usize },

    // Host LSP / filesystem / prompt responses & presence
    LspResponse { req_id: u64, result: RemoteLspResult },
    PathCompletions { req_id: u64, entries: Vec<String> },
    SearchResults { req_id: u64, matches: Vec<SearchHit> },
    PromptRequest { prompt_id: u64, buf_id: u64, kind: PromptKind, prompt: String, candidates: Vec<String> },
    PresenceUpdate { buf_id: u64, peers: Vec<RemotePeerCursor> },
    Error { code: ErrorCode, message: String, client_op_id: Option<u64> },
    Pong { seq: u64 },
}
```

---

## 5. Exact Sync Semantics & Codebase Mapping for All 5 Buffer Kinds

### 5.0 Critical Host Architecture Fix: Active vs. Inactive Documents
In [`src/editor/mod.rs`](file:///Users/kylegwinnup/repos/macros/src/editor/mod.rs), Macros keeps the currently focused buffer in `self.active: Document` and all other buffers in `self.buffers: Vec<Document>` (swapping on buffer switch). `Editor::edit()` only edits `self.active`!

**Required host refactor (Phase 2):**
- Give every `Document` a stable `id: u64` (`next_doc_id()`).
- **Single-choke-point mutation capture (never miss an out-of-band buffer write!):** Today, 9 call sites mutate `doc.buffer` directly outside `Editor::edit()` (`save.rs:302` auto-revert, `special.rs:84,111,150,173,359`, `mod.rs:2118,2122,2129` log appends, `anvil_repl.rs:230`). Route all of them through `Document::replace_text(range, text)` / `Document::reset_text(text)` which append to a lightweight `pending_multiplexer_edits` queue on `Document` (flushed to `MultiplexerHostState` at the end of each foreground tick — zero allocations when multiplexer is off!). That guarantees auto-reverts from `git checkout` / AI agents, compilation output, and REPL transcripts sync automatically alongside normal edits.
- Factor document-targeted mutation helpers (`edit_document_by_id`, `apply_grid_op_by_id`, `apply_hex_op_by_id`, `save_document_by_id`) that resolve `buf_id` in **either** `self.active` OR `self.buffers` and mutate it in place **without disturbing the host user's active buffer, cursor, or pane focus** — repainting any visible pane that happens to show that buffer.

### 5.0b Client Independence & Host-Side LSP / Workspace Routing
- **Client-local UX:** Modal editing mode (`evil` / `helix` / `emacs`), theme, font size, and split-pane layout are **100% client-local**! Clients arrange remote buffers freely across their own splits alongside local buffers (with optional `M-x multiplexer-follow <peer>` to mirror a peer's active buffer/scroll). On special buffers (e.g. `*magit*`), pure cursor motions (`j`/`k`/`n`/`p`) execute locally with 0 ms latency; only domain actions (`s`, `u`, `TAB`, `RET`, `g`) forward to the host as `SpecialAction`.
- **Host-side LSP & Diagnostics:** Language servers (`rust-analyzer`, `pyright`, `gopls`) run on the host where the toolchain and repo live. `DecorationState` includes the buffer's current `diagnostics` (so squiggles and gutter dots paint natively on the client), and invoking completion, hover, go-to-definition, references, code actions, or rename on a remote buffer sends `LspRequest` to the host (auto-subscribing to target remote buffers on cross-file go-to-definition!).
- **Remote File & Project Discovery:** `CompletePath` and `SearchProject` let `C-x C-f` and project grep/find-file work smoothly against the host filesystem via Helm/minibuffer.
- **Line-ending (`CRLF`/`LF`) fidelity:** `ByteEdit` carries exact UTF-8 byte offsets and raw strings, preserving CRLF files byte-for-byte end-to-end (matching `ropey`'s LF-only line-break config in `Cargo.toml`).

### 5.1 Text Buffers (`Buffer` rope + `Document`)
- **Revision log & 1D OT (`src/multiplexer/ot.rs`):**
  - Host keeps a bounded 256-entry ring buffer of `CommittedDelta { rev, origin_client, edits }` per buffer.
  - Client applies local keystrokes optimistically (0 ms local echo) and tracks `inflight_ops: VecDeque<PendingOp>`.
  - When `TextEdit { base_rev, client_op_id, edits }` arrives at the host:
    1. If `base_rev < ring_oldest_rev`: reply `Error { code: ResyncRequired }` + fresh `TextSnapshot`.
    2. Otherwise rebase `edits` against each intervening delta in `base_rev..current_rev` via deterministic 1D interval transform (`transform_edit(incoming, prior, tie_break_by_client_id)` where host = `client_id 0`).
    3. Validate UTF-8 char boundaries (`Buffer::clamp_range`) and check `doc.read_only` / `doc.narrow` (if narrowed and edit falls outside accessible bounds, reject cleanly with `Error { code: ReadOnlyOrNarrowed, client_op_id }` so client rolls back its optimistic op cleanly).
    4. Apply to the target `Document` (adjusting host cursor/overlays/highlighter via existing `apply_tracked_replace` logic), bump `rev`, and broadcast `TextDelta` with the **exact applied** byte edits.
  - On client receipt of `TextDelta`:
    - If `origin_client == self.client_id` and `ack_client_op` matches our oldest pending op: pop it (and if server transformed it due to a concurrent edit, reconcile local rope cleanly).
    - Otherwise transform our `inflight_ops` and local cursor/selection via `transform_pos`, apply to local `Buffer`, and let local tree-sitter reparse incrementally (zero syntax spans over the wire!).
- **Per-client selective undo:**
  - Tag each `UndoRecord` with `origin_client: u64` (0 = host). When a remote client sends `TextUndo { redo: false }`, host finds the latest un-undone record for that `client_id`, transforms its inverse edit forward through intervening deltas using `ot.rs`, and applies it as a normal revision-bumped `TextDelta` — so Client A pressing `C-/` never accidentally undoes the host's or Client B's edits!

### 5.2 Special Buffers (`magit`, `org`, `dired`, `*Help*`, `*Messages*`, `*compilation*`)
- Synced as Text + `DecorationState` (`special_mode`, `line_faces`, `line_icons`, `gutter_dots`, `diff_marks`, `narrow`, `overlays.{faces, hidden, folds, suffixes, indents, scales, fold_markers}`, and `line_images` referenced by `(line, sha256, width)` with lazy image fetch via `GET /v1/blobs/{sha256}`).
- **Interactive key/command routing (`SpecialAction`):**
  - Pressing `s`, `u`, `TAB`, `RET`, `g`, `org-todo`, etc. in a remote special buffer sends `SpecialAction { buf_id, action, point }` to the host.
  - Host executes the bound command against the target buffer (restoring the host user's `active` buffer & point immediately within the same foreground tick, or routing through `render_redirect`).
  - **Non-hijacking prompts:** While executing a remote `SpecialAction`, if the command invokes a minibuffer prompt, `y-or-n-p`, or Helm picker (e.g., Magit commit/branch or Dired rename), host **intercepts** it instead of hijacking the host user's GUI, sends `PromptRequest { prompt_id, kind, prompt, candidates }` to the requesting client, and resumes the callback on `PromptResponse`!

### 5.3 Terminal Buffers (`src/terminal.rs` / `src/editor/terminal.rs`)
- **Codebase note:** Terminals live in `Editor::terminals: HashMap<u64, Terminal>` (matched by `buffer_name`), NOT as a field on `Document`!
- **Host side:**
  - Map each terminal's `Document::id` (`buf_id`) to its `Terminal` entry.
  - On subscribe, serialize [`TermSnapshot`](file:///Users/kylegwinnup/repos/macros/src/terminal.rs) (cols, rows, cursor, RLE-encoded styled cells, scrollback window).
  - On `TermEvent::Wakeup`, coalesce at 60Hz (16 ms) and compute row-level diffs against the last broadcast snapshot → send compact `TermOutput` (plus `Title` / `Exit`).
  - Forward binary `0x01` `TermInput` frames straight to the PTY `EventLoopSender`.
  - Apply `multiplexer-terminal-resize-policy` (`active` Rex-style default, `smallest` tmux-style, or `host`-locked).
- **Client side (no local PTY!):**
  - Add a `RemoteTerminal { cols, rows, snapshot: TermSnapshot, title, exited }` source so [`TerminalElement`](file:///Users/kylegwinnup/repos/macros/src/element/terminal.rs) renders either a local `Terminal` OR a `RemoteTerminal` identically, while keystrokes in that pane emit binary `0x01` `TermInput` frames instead of writing to a local PTY.

### 5.4 Grid Buffers (`src/grid/` & `src/editor/grid/`)
- **Codebase note:** `GridElement` currently reads directly from a full in-memory `Workbook`. For remote 1M-row sheets, sending the whole workbook over WebSocket is unacceptable.
- **Client side (`GridSource` abstraction):**
  - Introduce `GridSource::Local(Workbook)` vs `GridSource::Remote(RemoteGridCache)` where `RemoteGridCache` holds `GridMeta` (sheets, extents, column types/widths, frozen panes, filters, dialect) + a sparse LRU cache of row chunks (`HashMap<(sheet, chunk_idx), Vec<RemoteRow>>`) + optimistic in-flight edits.
  - `GridElement` reads display strings, formulas, and `CellFmt` through `GridSource`; scrolling outside cached chunks triggers `UpdateViewport` and paints a subtle loading placeholder until the chunk arrives (~10–50ms).
- **Host side:**
  - Receives `GridOp` (`SetCell`, `ClearRange`, `InsertRows`, `DeleteRows`, `InsertCols`, `DeleteCols`, `Sort`, `SetFilter`, `SetCellFormat`, `AddSheet`, `DeleteSheet`, `RenameSheet`), applies it to `doc.grid.workbook`, runs [`formula::engine::Engine`](file:///Users/kylegwinnup/repos/macros/src/formula/engine/mod.rs) recalculation (including host Scheme formula functions!), and broadcasts `GridDelta` (changed cells + recalculated dependents + updated extents/formats).

### 5.5 Hex Buffers (`src/editor/hexbuf.rs` & `src/hexview/`)
- **Codebase note:** `HexDoc` currently holds `HexData(Vec<u8>)` in full.
- **Client side (`HexSource` abstraction):**
  - Introduce `HexSource::Local(HexData)` vs `HexSource::Remote(PagedHexCache)` (total `byte_len` + LRU cache of 64 KiB pages fetched on demand via `GET /v1/buffers/{id}/bytes?offset=...&len=65536` or binary WS frame `0x02`).
  - `HexElement` reads bytes through `HexSource` (showing `··` while a scrolled page is in flight) and sends `HexEdit` (`Overwrite`, `Insert`, `Delete` — matching [`HexOp`](file:///Users/kylegwinnup/repos/macros/src/hexview/cmd.rs)) to the host.
- **Host side:**
  - Applies `HexEdit` to `doc.hex.data` (using `buf_id`), bumps `rev`, and broadcasts compact binary `HexDelta` frames (`0x02`) to all subscribed clients.

---

## 6. Security, Access Control, Backpressure & Lifecycle

1. **Zero public exposure:** `TailnetTransport` listens only on the private tailnet (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`).
2. **Cryptographic identity & ACL (`multiplexer-auth-policy`):**
   - `owner-only` *(default)*: Only peers whose verified `WhoIs` Tailscale user matches the host's `SelfNode` user may connect. **Fail-closed for tagged devices:** if `SelfNode` was registered via a `tag:...` auth key (assigned Tailscale's shared `tagged-devices` pseudo-user), `owner-only` refuses connections until an explicit `tailnet-allowlist` or token policy is configured.
   - `tailnet-allowlist`: Explicit `(email-or-tag -> ReadOnly | ReadWrite)` list.
   - `token`: Constant-time Bearer token check (mandatory on `LocalHttpsTransport`; optional second factor on Tailnet).
   - `EvalCommand` and `OpenFile` / `KillBuffer` are **owner-only** unless explicitly permitted.
3. **Sensitive-buffer denylist (default-safe):**
   - Built-in exclusion patterns (`multiplexer-exclude-patterns`): `*authinfo*`, `*.gpg`, `*.env`, `*.pem`, `*.key`, `*mcp-server*`, `*multiplexer*`, plus any buffer with buffer-local `multiplexer-private = "t"` are hidden from `/v1/buffers` and rejected on `Subscribe` unless explicitly shared with `M-x multiplexer-share-buffer`.
4. **Slow-client backpressure & DoS bounds:**
   - Every client connection has a bounded outbound queue (256 frames) drained by its own writer task; host UI **never blocks** on network I/O.
   - Cap single `TextEdit` / `HexEdit` payload size (16 MiB), `GridOp` range size, and max inflight ops per client (64) to protect host memory.
   - When a client's queue nears capacity, coalesce pending `TermOutput` / `DecorationsDelta` / `PresenceUpdate` frames; if it overflows on required text/grid/hex deltas, close cleanly with `Error { code: SlowConsumer }` so the client reconnects and resyncs.
5. **Reconnect & shutdown resilience:**
   - On host exit, broadcast `HostShuttingDown`; clients flip proxy buffers to `[disconnected / read-only]` so no local unsaved view is lost.
   - On network drop (laptop sleep/wake, Wi-Fi switch), client backs off exponentially (`0.5s → 1s → 2s → 5s → 10s`), reconnects, and resumes every subscribed buffer via `Subscribe { buf_id, last_seen_rev }` — receiving only missed deltas if within the 256-op ring, or a clean snapshot otherwise.
   - Full connection, auth-failure, and command audit log recorded in `*multiplexer-log*`.

---

## 7. Configuration, Setup & Interactive `*multiplexer*` Pairing UI

### 7.1 Two-Layer Persistence (`config.json` / `hosts.json` + `init.scm` Overrides)
- Settings configured interactively in `*multiplexer*` persist atomically (mode `0600`) to `<state_dir>/multiplexer/config.json`, and paired/saved remote hosts persist to `<state_dir>/multiplexer/hosts.json` — so users never have to hand-edit `init.scm`.
- Explicit `(set-option "multiplexer-..." ...)` calls in `init.scm` override saved UI defaults for dotfile-driven workflows.

### 7.2 Interactive `*multiplexer*` Dashboard (`M-x multiplexer`, `scheme/multiplexer.scm`)
A Magit-style special buffer usable by both keyboard (`RET` / `s` / `p` / `a` / `o` / `y` / `k` / `f` / `g` / `q`) and mouse clicks, organized into 4 live-updating sections:

1. **This Device — Guided Tailscale Setup (`[s] Set up Tailscale`):**
   - Prompts for device name (default `macros-<hostname>`), persistent vs. ephemeral device, and auth method (**Browser Login (default)** vs. Auth Key).
   - **Browser Login flow:** Calls `/machine/register`, automatically opens the Tailscale approval URL (`https://login.tailscale.com/a/...`) in the OS browser (reusing `crate::update::open_url`), keeps a clickable `[o] Open approval URL in browser` + `[y] Copy URL` line in `*multiplexer*`, and updates live step-by-step:
     `✓ Device keys generated → ✓ Approved in Tailscale → ✓ HTTPS cert issued → ● Online (https://macros-mbp.tailnet.ts.net)`
   - If `MapResponse.CertDomains` is empty (MagicDNS / HTTPS certs not yet enabled on the tailnet), renders an inline guided checklist with a clickable link to `https://login.tailscale.com/admin/dns` and `[r] Recheck`.
2. **Pair Another Macros Instance (`[p] Pair a Client` / `[a] Pair / Attach`):**
   - **Host side (`[p]`):** Generates a short-lived (5-minute, single-use, cryptographically random) pairing code and pairing URI:
     - Tailscale: `macros+pair://macros-mbp.tailnet.ts.net?code=<CODE>`
     - Local HTTPS: `macros+pair://192.168.1.5:7820?fp=<SHA256>&code=<CODE>`
   - **Crisp inline PNG QR code (`src/multiplexer/qr.rs`):** Encodes the pairing URI with a pure-Rust MIT/Apache QR generator (`qrcode` crate, verified against `deny.toml`), rasterizes a sharp monochrome PNG (quiet zone + integer module scaling) using the existing `image` crate into `<cache_dir>/multiplexer/pair-qr.png`, and displays it directly inside `*multiplexer*` via Macros' existing inline image renderer (`set-line-image`) — alongside `[y] Copy pairing link` and a live expiry countdown. (On pairing completion or expiry, the temporary PNG is deleted and the code is invalidated.)
   - **Client side (`[a]` / `M-x multiplexer-pair`):** Paste the pairing link (or pick a saved host via Helm). Client verifies TLS (WebPKI for `*.ts.net`, pinned `fp` for `LocalHttps`), calls `POST /v1/pair/exchange` to redeem the single-use code, saves the host bookmark in `<state_dir>/multiplexer/hosts.json`, and attaches immediately.
3. **Access & Sharing Toggles:**
   - Interactive toggles for `Access Policy` (`Owner Only` / `Tailnet Allowlist` / `Token`), `Terminal Resize` (`Active` / `Smallest` / `Host`), and per-buffer shared vs. `🔒 Private` status (clearly flagging excluded buffers like `*authinfo*` and `.env`).
4. **Connected Clients & Saved Remote Hosts:**
   - Live client list (`tailnet user`, `device`, `active buffer`, `RTT ms`) with `[k] Kick` and `[f] Follow`.
   - Saved remote hosts with live reachability status, `[RET]` to connect and open the remote buffer Helm picker, `[d]` to disconnect, and `[x]` to forget.

### 7.3 Remote Buffer Naming & `list-buffers` / `ibuffer` Integration
- **Canonical naming (`host:name`):** Every remote buffer is prefixed with `<host>:` — e.g., `workstation:main.rs`, `workstation:*magit*`, `workstation:*terminal*`, `workstation:sales.xlsx` (using the saved host alias or Tailscale short hostname; uniquified as `workstation:mod.rs<editor>` when two files on the same host share a basename). Typing `<host>:` in `list-buffers` / `C-x b` immediately narrows to all buffers on that server.
- **Multi-source `list-buffers` / `C-x b` (`scheme/helm.scm`):**
  - **`Buffers` source:** Open local buffers + already-subscribed remote buffers (`host:name`, with dimmed right-aligned marginalia like `workstation · rust-mode` or `workstation · disconnected`).
  - **`Remote: <host>` source(s):** Unsubscribed buffers currently open on each connected server (`host:name`, marginalia `remote · <kind>`). Pressing `RET` subscribes on demand and switches straight to it.
- **`ibuffer` (`C-x C-b`, `scheme/ui-ibuffer.scm`):** Lists attached remote buffers with their `host:name` prefix and classifies the `Type` column as `remote (<host>)` / `remote:term (<host>)` / `remote:grid (<host>)` / `remote:hex (<host>)`.
- **Special-buffer classification fix:** Update `is_special_buffer_name` (`src/editor/buffers/mod.rs`) and `helm-buffer-candidate` (`scheme/helm.scm`) to check `doc.remote` / the unprefixed remote buffer name rather than only `starts_with('*')`, so `workstation:*magit*` and `workstation:*Help*` keep full special-buffer semantics.

---

## 8. Module Layout & Settings

```
src/
  multiplexer/
    mod.rs              # Public types, MultiplexerConfig, BufferId, ErrorCode, PeerPermissions
    config.rs           # Atomic config.json & hosts.json persistence + init.scm option merge
    qr.rs               # Pure-Rust QR -> crisp PNG generator (using existing `image` crate) for `*multiplexer*`
    protocol.rs         # ClientMsg / ServerMsg JSON schemas + binary frame codec + /v1/pair/exchange
    ot.rs               # 1D byte-range OT transform, cursor shift, selective undo, 256-op ring
    transport/
      mod.rs            # MultiplexerTransport trait, PeerIdentity, TransportStatus, AuthPolicy
      local_https.rs    # Standard TCP + rustls (ring) + self-signed cert / SHA-256 fingerprint
      tailnet/
        mod.rs          # Pure-Rust Tailnet node lifecycle, filelock, WhoIs resolver
        control.rs      # TS2021 Noise_IK + h2 control plane, /machine/register, incremental NetmapState
        dataplane.rs    # Pure-Rust WireGuard + DERP relay (+ optional STUN/DISCO) + smoltcp TCP/IP
        acme.rs         # Automated Let's Encrypt DNS-01 via /machine/set-dns + atomic cert cache + hot-reload
    server.rs           # HTTPS router + tungstenite WS upgrade + bounded pub/sub hub + pairing code store
    client.rs           # HTTPS + WS client, WebPKI / pinned-fingerprint TLS, reconnect + blob/page fetcher
  editor/
    multiplexer_host.rs         # Editor <-> MultiplexerServer bridge, doc-by-id mutation helpers, remote prompt interception
    multiplexer_client.rs       # RemoteDocHandle, RemoteTerminal, RemoteGridCache, PagedHexCache, presence UI
scheme/
  multiplexer.scm               # Interactive `*multiplexer*` setup/pairing dashboard, M-x multiplexer-* commands, Helm pickers & modeline
```

**Settings (`src/settings.rs` via `option_getters!`):**
`multiplexer-server` (`bool`, default `false`), `multiplexer-transport` (`"tailnet"` | `"local-https"`), `multiplexer-hostname` (`String`), `multiplexer-control-url` (`String`, default Tailscale), `multiplexer-ephemeral` (`bool`, default `false`), `multiplexer-auth-policy` (`"owner-only"` | `"tailnet-allowlist"` | `"token"`), `multiplexer-terminal-resize-policy` (`"active"` | `"smallest"` | `"host"`), `multiplexer-local-https-port` (`u16`), `multiplexer-exclude-patterns` (`String`).

---

## 9. Phased Implementation Roadmap (6 Incremental PRs)

### Phase 1: Protocol, OT Engine & Local HTTPS Transport
- Implement `src/multiplexer/{mod,protocol,ot,server}.rs` and `src/multiplexer/transport/{mod,local_https}.rs`.
- Full property/unit test suite for `ot.rs` (concurrent inserts, overlapping deletes, tie-breaking, UTF-8 boundary preservation, cursor shift, selective undo, ring overflow → `ResyncRequired`).
- Loopback TLS (`rustls` + `ring`) + `tungstenite` WS integration tests covering auth, pinned fingerprint verification, binary framing, `/v1/buffers`, `/v1/blobs/{sha256}`, and slow-client backpressure.

### Phase 2: Host Integration for All 5 Buffer Kinds (`src/editor/multiplexer_host.rs`)
- Add `Document::id: u64` and refactor document-targeted mutation helpers (`edit_document_by_id`, `apply_grid_op_by_id`, `apply_hex_op_by_id`, `save_document_by_id`) so remote edits never disrupt the host user's active buffer/pane.
- Wire host snapshot/delta publishers + inbound handlers for Text (with selective undo), Special (with `Overlays`, `line_images` blob store, and non-hijacking `PromptRequest` forwarding), Terminal (60Hz coalesced diffs + resize policy), Grid (viewport-paged snapshots + `Workbook`/`Engine` recalc deltas), and Hex (64 KiB ranged byte serving + `HexEdit` binary deltas).
- Enforce sensitive-buffer denylist and `PeerPermissions`.
- **Verification:** Headless `TestAppContext` + live TLS/WS test client exercising full read/write round-trips on all 5 buffer kinds (including editing an inactive buffer while the host edits another!).

### Phase 3: Native Macros-to-Macros Client & UX (`src/multiplexer/client.rs`, `src/editor/multiplexer_client.rs`, `scheme/multiplexer.scm`)
- Implement `MultiplexerClient` with exponential-backoff reconnect, `last_seen_rev` catch-up, and WebPKI / pinned-fingerprint TLS.
- Refactor `TerminalElement`, `GridElement`, and `HexElement` to read through `TermSource`, `GridSource` (`RemoteGridCache`), and `HexSource` (`PagedHexCache`) so remote buffers render natively with zero local PTY and zero full-file RAM spikes.
- Add optimistic local echo + OT reconciliation for text, remote peer cursor/label rendering in `src/element/decorations.rs`, and remote prompt UI handling (`PromptRequest` → local minibuffer/Helm → `PromptResponse`).
- Ship `src/multiplexer/{config,qr}.rs` + `scheme/multiplexer.scm`: interactive `*multiplexer*` dashboard (pairing URI + crisp inline PNG QR code via `set-line-image`, `POST /v1/pair/exchange`, saved `hosts.json`/`config.json`, access/sharing toggles, connected clients kick/follow, `host:name` prefixing + multi-source `list-buffers` (`helm.scm`) & `ibuffer` (`ui-ibuffer.scm`) integration, `--attach <url>`, and modeline status).
- **Verification:** Two live `./target/debug/macros` instances tested end-to-end via MCP: simultaneous two-way editing across a text file, `*magit*` special buffer, embedded terminal, CSV/XLSX grid, and hex buffer!

### Phase 4: Pure-Rust Tailscale Device Registration & Automatic `*.ts.net` HTTPS
- **Spike first:** Audit pure-Rust Tailscale/WireGuard/ACME crates against [`deny.toml`](file:///Users/kylegwinnup/repos/macros/deny.toml) (`cargo deny check`), `ring`-only `rustls`, and macOS/Linux/Windows compilation.
- Implement `src/multiplexer/transport/tailnet/{mod,control,dataplane,acme}.rs`:
  - TS2021 Noise_IK + `h2` control plane, `/machine/register` (browser login auto-opening the Tailscale approval URL via `open_url` + live step progress in `*multiplexer*`, plus optional authkey), incremental `NetmapState`, `filelock`-guarded persistent profiles + `--multiplexer-ephemeral`.
  - Pure-Rust WireGuard + DERP relay (Phase 4a) + `smoltcp` TCP/IP listener on `:443` + `WhoIs` peer identity resolution.
  - Automated Let's Encrypt DNS-01 cert provisioning via `/machine/set-dns` with atomic cert storage, rate-limit backoff, hot-reloading, and actionable MagicDNS/HTTPS setup diagnostics.
  - Phase 4b: STUN/DISCO direct UDP upgrade + optional client-side userspace Tailnet dialer (for machines without system `tailscaled`).
- **Verification:** Fully offline, deterministic CI test harness (`src/multiplexer/transport/tailnet/tests.rs`) spinning up an in-process mock TS2021 control server + mock DERP relay + mock ACME (or Pebble) server to exercise Noise_IK, incremental `NetmapState`, WireGuard, DERP, `smoltcp` `:443`, `rustls`, and `MultiplexerServer` attach end-to-end in < 2s with zero Tailscale secrets in CI; plus manual E2E registration of a real `macros-<host>.<tailnet>.ts.net` device (and optional Headscale smoke test).

### Phase 5: Hardening, Large-Buffer Stress Tests & CLI/Docs
- Stress-test reconnect/sleep-wake catch-up, 100k-line text, 1M-row Grid, 500MB Hex, noisy PTY output, and concurrent multi-client fuzzing.
- Add `macros --multiplexer-list <url>` / `macros --multiplexer-attach <url>` CLI ergonomics and publish `web/content/docs/multiplexer.md`.

### Phase 6 (Follow-Up): Headless Daemon Mode (`macros --serve`)
- Extract `SessionCore` (documents, terminals, grid/hex, `ScriptEngine`, LSP clients, FS watcher) from GPUI `Window`/`Render` into a UI-free event loop so `macros --serve --tailscale` runs on headless Linux servers / VMs / containers without X11/Wayland, completing the full Rex-style persistent remote workspace experience.
