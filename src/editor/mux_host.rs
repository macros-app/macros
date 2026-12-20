//! Host-side editor integration for the HTTPS Buffer Multiplexer (`src/mux/`).
//!
//! Mirrors `src/editor/mcp.rs`: background `MuxServer` connection threads never
//! touch [`Editor`] directly. Every editor read/write crosses an unbounded
//! channel (`MuxHostRequest`) and executes on GPUI's foreground task, while
//! [`MuxHostState`] broadcasts live edits, decorations, terminal frames, grid
//! recalculations, and hex mutations out to subscribed clients via [`MuxHub`].
//!
//! Key invariant (Phase 2): remote edits to a buffer target `Document::id`
//! directly in **either** `self.active` OR `self.inactive`, so a remote client
//! editing `bar.rs` never disturbs the host user's active buffer, cursor, or
//! pane focus.

// Temporary while Phases 3–4 wire Scheme primitives & Tailscale UI onto the host API.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures::StreamExt;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use sha2::{Digest, Sha256};

use super::*;
use crate::mux::ot::{RevisionLog, clamp_char_boundary};
use crate::mux::protocol::{
    BufferSummary, ByteEdit, ClientMsg, DecorationState, ErrorCode, GridAppliedDelta, GridMeta,
    GridMutation, GridSheetMeta, GridViewportData, HexMutation, PromptKind, RemoteLspKind,
    RemoteLspResult, SearchHit, ServerMsg, SpecialInput, TextMeta, ViewportHint, WireCellStyle,
    WireDiagnostic, WireGridCell, WireLineImage, WireTermDelta, WireTermRow, WireTermRun,
    WireTermSnapshot,
};
use crate::mux::server::{ActivePairing, ConnectedClientInfo, MuxBackend, MuxHub, MuxServer};
use crate::mux::transport::{AuthPolicy, MuxTransport, TransportStatus};
use crate::mux::{
    AccessLevel, BufferId, BufferKind, ClientId, DEFAULT_EXCLUDE_PATTERNS, HOST_CLIENT_ID,
    PeerPermissions, TerminalResizePolicy, is_excluded_buffer,
};

/// Maximum time a server worker thread waits for the foreground editor.
const HOST_ASK_TIMEOUT: Duration = Duration::from_secs(15);
/// Default rows streamed in a Grid viewport snapshot when no hint is provided.
const DEFAULT_GRID_ROWS: usize = 200;
/// Default columns streamed in a Grid viewport snapshot when no hint is provided.
const DEFAULT_GRID_COLS: usize = 40;
/// Default Hex page window size (64 KiB).
const DEFAULT_HEX_PAGE: usize = 64 * 1024;
/// Minimum interval between broadcast terminal frames per buffer (~60Hz).
const TERM_THROTTLE: Duration = Duration::from_millis(16);

type ReadBytesResult = Result<(Vec<u8>, usize), (ErrorCode, String)>;

/// Work a background `MuxServer` thread asks the GPUI foreground [`Editor`] to do.
pub(crate) enum MuxHostRequest {
    ListBuffers(Sender<Vec<BufferSummary>>),
    Subscribe {
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
        reply: Sender<Result<Vec<ServerMsg>, (ErrorCode, String)>>,
    },
    ReadBufferBytes {
        buf_id: BufferId,
        offset: usize,
        len: usize,
        reply: Sender<ReadBytesResult>,
    },
    ClientMsg {
        client_id: ClientId,
        perms: PeerPermissions,
        msg: ClientMsg,
        reply: Sender<Vec<ServerMsg>>,
    },
    TermInput {
        buf_id: BufferId,
        bytes: Vec<u8>,
    },
    ClientDisconnected(ClientId),
    Log(String),
}

/// Per-buffer revision, terminal diff, and resize tracking kept on the host.
struct BufferSyncState {
    rev_log: RevisionLog,
    last_term_rows: Option<Vec<WireTermRow>>,
    last_term_push: Option<Instant>,
    /// Per-client requested terminal `(cols, rows)` for `Smallest`/`Active` resize.
    term_client_sizes: HashMap<ClientId, (u16, u16)>,
}

impl Default for BufferSyncState {
    fn default() -> Self {
        Self {
            rev_log: RevisionLog::new(0),
            last_term_rows: None,
            last_term_push: None,
            term_client_sizes: HashMap::new(),
        }
    }
}

/// Shared host-side state accessed by both foreground editor hooks and blob reads.
pub(crate) struct HostSyncStore {
    session_id: String,
    pub(super) host_name: String,
    cwd: String,
    exclude_patterns: Vec<String>,
    /// Buffers explicitly shared by the user via `mux-share-buffer`, overriding
    /// sensitive-buffer exclusion patterns.
    explicit_shared: HashSet<BufferId>,
    /// Buffers explicitly hidden via `mux-unshare-buffer`.
    explicit_private: HashSet<BufferId>,
    /// Content-addressed blob cache (`sha256 -> bytes`) for inline images.
    blobs: HashMap<String, Vec<u8>>,
    /// Per-buffer revision logs & terminal diff caches.
    buffers: HashMap<BufferId, BufferSyncState>,
    /// Resize policy for multiplexed terminals.
    resize_policy: TerminalResizePolicy,
    /// Pending remote prompts (`prompt_id -> (client_id, callback_expr)`).
    pending_prompts: HashMap<u64, (ClientId, String)>,
    next_prompt_id: u64,
    /// Guard flag: while applying a remote edit on the foreground, suppress
    /// re-broadcasting it as a host-originated edit.
    suppress_host_broadcast: bool,
}

impl HostSyncStore {
    fn new(
        host_name: String,
        cwd: String,
        extra_excludes: &str,
        resize_policy: TerminalResizePolicy,
    ) -> Self {
        let mut exclude_patterns: Vec<String> = DEFAULT_EXCLUDE_PATTERNS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        for pat in extra_excludes
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            exclude_patterns.push(pat.to_string());
        }
        Self {
            session_id: crate::mux::server::new_session_id(),
            host_name,
            cwd,
            exclude_patterns,
            explicit_shared: HashSet::new(),
            explicit_private: HashSet::new(),
            blobs: HashMap::new(),
            buffers: HashMap::new(),
            resize_policy,
            pending_prompts: HashMap::new(),
            next_prompt_id: 1,
            suppress_host_broadcast: false,
        }
    }

    fn is_buffer_allowed(&self, doc: &Document) -> bool {
        if self.explicit_private.contains(&doc.id) {
            return false;
        }
        if doc
            .locals
            .get("mux-private")
            .is_some_and(|v| v == "t" || v == "true")
            && !self.explicit_shared.contains(&doc.id)
        {
            return false;
        }
        if self.explicit_shared.contains(&doc.id) {
            return true;
        }
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        !is_excluded_buffer(&doc.name, path_str.as_deref(), &self.exclude_patterns)
    }

    fn buf_state(&mut self, buf_id: BufferId) -> &mut BufferSyncState {
        self.buffers.entry(buf_id).or_default()
    }

    fn current_rev(&self, buf_id: BufferId) -> u64 {
        self.buffers
            .get(&buf_id)
            .map(|b| b.rev_log.current_rev())
            .unwrap_or(0)
    }
}

/// Live host multiplexer state attached to [`Editor`].
pub(crate) struct MuxHostState {
    pub(crate) server: MuxServer,
    pub(crate) hub: Arc<MuxHub>,
    pub(crate) sync: Arc<Mutex<HostSyncStore>>,
    /// Active pairing QR PNG path (cleaned up on revoke/stop).
    pub(crate) active_qr_path: Option<PathBuf>,
    _drain: Task<()>,
}

impl MuxHostState {
    #[allow(dead_code)]
    pub(crate) fn status(&self) -> TransportStatus {
        self.server.status()
    }

    #[allow(dead_code)]
    pub(crate) fn connected_clients(&self) -> Vec<ConnectedClientInfo> {
        self.hub.connected_clients()
    }

    #[allow(dead_code)]
    pub(crate) fn active_pairing(&self) -> Option<ActivePairing> {
        self.server.pairing().active()
    }
}

impl Drop for MuxHostState {
    fn drop(&mut self) {
        if let Some(p) = self.active_qr_path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct EditorMuxBackend {
    sync: Arc<Mutex<HostSyncStore>>,
    tx: futures::channel::mpsc::UnboundedSender<MuxHostRequest>,
}

impl EditorMuxBackend {
    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> MuxHostRequest) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.tx.unbounded_send(make(tx)).ok()?;
        rx.recv_timeout(HOST_ASK_TIMEOUT).ok()
    }
}

impl MuxBackend for EditorMuxBackend {
    fn session_id(&self) -> String {
        self.sync.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.sync.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.sync.lock().unwrap().cwd.clone()
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        self.ask(MuxHostRequest::ListBuffers).unwrap_or_default()
    }

    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        self.ask(|reply| MuxHostRequest::Subscribe {
            client_id,
            buf_id,
            last_seen_rev,
            viewport,
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        self.ask(|reply| MuxHostRequest::ReadBufferBytes {
            buf_id,
            offset,
            len,
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
        self.sync.lock().unwrap().blobs.get(sha256).cloned()
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        self.ask(|reply| MuxHostRequest::ClientMsg {
            client_id,
            perms: perms.clone(),
            msg,
            reply,
        })
        .unwrap_or_else(|| {
            vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: "editor did not respond".into(),
                client_op_id: None,
            }]
        })
    }

    fn handle_term_input(
        &self,
        _client_id: ClientId,
        _perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        let _ = self.tx.unbounded_send(MuxHostRequest::TermInput {
            buf_id,
            bytes: bytes.to_vec(),
        });
    }

    fn on_client_disconnected(&self, client_id: ClientId) {
        let _ = self
            .tx
            .unbounded_send(MuxHostRequest::ClientDisconnected(client_id));
    }

    fn log(&self, line: String) {
        let _ = self.tx.unbounded_send(MuxHostRequest::Log(line));
    }
}

/// Foreground drain loop forwarding [`MuxHostRequest`]s onto [`Editor`].
async fn drain_mux_host(
    mut rx: futures::channel::mpsc::UnboundedReceiver<MuxHostRequest>,
    editor: WeakEntity<Editor>,
    cx: &mut AsyncApp,
) {
    while let Some(req) = rx.next().await {
        let ok = editor
            .update(cx, |ed, cx| ed.handle_mux_host_request(req, cx))
            .is_ok();
        if !ok {
            break;
        }
    }
}

impl Editor {
    /// Start hosting this Macros session on `transport` with `auth_policy`.
    pub(crate) fn start_mux_host(
        &mut self,
        transport: Arc<dyn MuxTransport>,
        auth_policy: AuthPolicy,
        host_name: String,
        cx: &mut Context<Self>,
    ) {
        self.stop_mux_host("restarting", cx);
        let settings = cx.global::<crate::settings::Settings>();
        let resize_policy = TerminalResizePolicy::parse(settings.mux_terminal_resize_policy());
        let extra_excludes = settings.mux_exclude_patterns().to_string();

        let sync = Arc::new(Mutex::new(HostSyncStore::new(
            host_name,
            self.process_cwd.clone(),
            &extra_excludes,
            resize_policy,
        )));
        let hub = Arc::new(MuxHub::new());
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let backend: Arc<dyn MuxBackend> = Arc::new(EditorMuxBackend {
            sync: sync.clone(),
            tx,
        });
        let server = MuxServer::start(transport, auth_policy, backend, hub.clone());
        let drain = cx.spawn(async move |weak, cx| {
            drain_mux_host(rx, weak, cx).await;
        });

        self.mux_host = Some(MuxHostState {
            server,
            hub,
            sync,
            active_qr_path: None,
            _drain: drain,
        });
        self.publish_mux_ui_snapshot();
        self.refresh_mux_dashboard(cx);
        cx.notify();
    }

    /// Stop the running mux host server, notifying connected clients cleanly.
    pub(crate) fn stop_mux_host(&mut self, reason: &str, cx: &mut Context<Self>) {
        if let Some(host) = self.mux_host.take() {
            host.server.stop(reason);
            self.publish_mux_ui_snapshot();
            self.refresh_mux_dashboard(cx);
            cx.notify();
        }
    }

    /// Explicitly share (`share = true`) or hide (`share = false`) a buffer by ID.
    pub(crate) fn mux_host_set_buffer_shared(
        &mut self,
        buf_id: BufferId,
        share: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let hub = host.hub.clone();
        {
            let mut sync = host.sync.lock().unwrap();
            if share {
                sync.explicit_private.remove(&buf_id);
                sync.explicit_shared.insert(buf_id);
            } else {
                sync.explicit_shared.remove(&buf_id);
                sync.explicit_private.insert(buf_id);
            }
        }
        if share {
            if let Some(summary) = self.mux_summary_for_id(buf_id) {
                hub.broadcast_all(ServerMsg::BufferAdded { summary });
            }
        } else {
            hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
        }
        self.publish_mux_ui_snapshot();
        self.refresh_mux_dashboard(cx);
        cx.notify();
    }

    /// Generate a fresh 5-min pairing code + crisp inline PNG QR file in cache.
    pub(crate) fn mux_host_create_pairing(
        &mut self,
        level: AccessLevel,
        cx: &mut Context<Self>,
    ) -> Result<(ActivePairing, PathBuf), String> {
        let host = self
            .mux_host
            .as_mut()
            .ok_or_else(|| "mux host is not running".to_string())?;
        let pairing = host.server.create_pairing(level)?;
        let qr_path = crate::mux::mux_cache_dir().join(format!("pair-qr-{}.png", pairing.code));
        crate::mux::qr::write_qr_png(&pairing.uri, &qr_path)?;
        if let Some(old) = host.active_qr_path.replace(qr_path.clone())
            && old != qr_path
        {
            let _ = std::fs::remove_file(old);
        }
        self.publish_mux_ui_snapshot();
        self.refresh_mux_dashboard(cx);
        Ok((pairing, qr_path))
    }

    /// Revoke the active pairing code and remove its temporary QR PNG.
    pub(crate) fn mux_host_revoke_pairing(&mut self, cx: &mut Context<Self>) {
        if let Some(host) = self.mux_host.as_mut() {
            host.server.pairing().revoke();
            if let Some(p) = host.active_qr_path.take() {
                let _ = std::fs::remove_file(p);
            }
            self.publish_mux_ui_snapshot();
            self.refresh_mux_dashboard(cx);
        }
    }

    // ── Document lookup by stable BufferId (active OR inactive) ─────────────

    pub(super) fn doc_by_id(&self, buf_id: BufferId) -> Option<&Document> {
        if self.active.id == buf_id {
            Some(&self.active)
        } else {
            self.inactive.iter().find(|d| d.id == buf_id)
        }
    }

    pub(super) fn doc_by_id_mut(&mut self, buf_id: BufferId) -> Option<&mut Document> {
        if self.active.id == buf_id {
            Some(&mut self.active)
        } else {
            self.inactive.iter_mut().find(|d| d.id == buf_id)
        }
    }

    fn buffer_kind_of(&self, doc: &Document) -> BufferKind {
        if doc.grid.is_some() {
            BufferKind::Grid
        } else if doc.hex.is_some() {
            BufferKind::Hex
        } else if self.terminals.values().any(|t| t.buffer_name == doc.name) {
            BufferKind::Terminal
        } else if doc.special.is_some() {
            BufferKind::Special
        } else {
            BufferKind::Text
        }
    }

    fn mux_summary_of(&self, doc: &Document, rev: u64) -> BufferSummary {
        let kind = self.buffer_kind_of(doc);
        let size_hint = match kind {
            BufferKind::Grid => doc.grid.as_ref().map(|g| g.wb.used_rows(0)).unwrap_or(0),
            BufferKind::Hex => doc.hex.as_ref().map(|h| h.data.len()).unwrap_or(0),
            BufferKind::Terminal => self
                .terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .map(|_| 24)
                .unwrap_or(0),
            BufferKind::Text | BufferKind::Special => doc.buffer.len(),
        };
        BufferSummary {
            buf_id: doc.id,
            name: doc.name.clone(),
            kind,
            path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            major_mode: doc.modes.major().to_string(),
            modified: doc.modified,
            read_only: doc.read_only,
            rev,
            special_mode: doc.special.clone(),
            size_hint,
        }
    }

    fn mux_summary_for_id(&self, buf_id: BufferId) -> Option<BufferSummary> {
        let host = self.mux_host.as_ref()?;
        let doc = self.doc_by_id(buf_id)?;
        let sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return None;
        }
        Some(self.mux_summary_of(doc, sync.current_rev(buf_id)))
    }

    // ── Host -> Client live broadcast hooks (called by Editor mutations) ────

    /// Record and broadcast a host-originated text edit (no-op when mux is off
    /// or when applying an inbound remote edit).
    pub(super) fn mux_host_on_text_edit(
        &self,
        buf_id: BufferId,
        start: usize,
        old_end: usize,
        removed: &str,
        inserted: &str,
    ) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let mut sync = host.sync.lock().unwrap();
        if sync.suppress_host_broadcast || !sync.is_buffer_allowed(doc) {
            return;
        }
        let fwd = ByteEdit::new(start, old_end, inserted);
        let inv = ByteEdit::new(start, start + inserted.len(), removed);
        let rev = sync
            .buf_state(buf_id)
            .rev_log
            .push(HOST_CLIENT_ID, vec![fwd.clone()], vec![inv]);
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: HOST_CLIENT_ID,
                ack_client_op: None,
                edits: vec![fwd],
            },
        );
    }

    /// Broadcast a full text + decorations replacement (e.g., `render_buffer_quiet`,
    /// `revert_buffer`) to subscribed clients.
    pub(super) fn mux_host_on_doc_replaced(&self, buf_id: BufferId) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let (rev, msg) = {
            let mut sync = host.sync.lock().unwrap();
            if sync.suppress_host_broadcast || !sync.is_buffer_allowed(doc) {
                return;
            }
            let text = doc.buffer.full_text();
            let rev = sync
                .buf_state(buf_id)
                .rev_log
                .push(HOST_CLIENT_ID, vec![], vec![]);
            let meta = build_text_meta(doc);
            let dec = self.build_decorations(doc, &mut sync);
            (
                rev,
                ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text,
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                },
            )
        };
        let _ = rev;
        host.hub.broadcast_to_subscribers(buf_id, msg);
    }

    /// Broadcast updated decorations/overlays for `buf_id`.
    #[allow(dead_code)]
    pub(super) fn mux_host_on_decorations_changed(&self, buf_id: BufferId) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let mut sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let rev = sync.current_rev(buf_id);
        let dec = self.build_decorations(doc, &mut sync);
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::DecorationsDelta {
                buf_id,
                rev,
                decorations: Box::new(dec),
            },
        );
    }

    /// Broadcast throttled terminal row diffs when terminal `term_id` wakes up.
    pub(super) fn mux_host_on_terminal_wakeup(&self, term_id: u64) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let Some(term) = self.terminals.get(&term_id) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&term.buffer_name) else {
            return;
        };
        let buf_id = doc.id;
        let mut sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let now = Instant::now();
        if let Some(last) = sync.buf_state(buf_id).last_term_push
            && now.duration_since(last) < TERM_THROTTLE
            && !term.exited
        {
            return;
        }
        let wire_snap = snapshot_terminal(term);
        let state = sync.buf_state(buf_id);
        let dirty_rows = diff_term_rows(state.last_term_rows.as_deref(), &wire_snap.lines);
        state.last_term_rows = Some(wire_snap.lines.clone());
        state.last_term_push = Some(now);
        let rev = state.rev_log.push(HOST_CLIENT_ID, vec![], vec![]);
        let title = if term.title.is_empty() {
            None
        } else {
            Some(term.title.clone())
        };
        let exited = term.exited;
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TermOutput {
                buf_id,
                rev,
                title,
                exited,
                delta: WireTermDelta {
                    cols: wire_snap.cols,
                    rows: wire_snap.rows,
                    cursor_col: wire_snap.cursor_col,
                    cursor_row: wire_snap.cursor_row,
                    cursor_visible: wire_snap.cursor_visible,
                    dirty_rows,
                },
            },
        );
    }

    /// Broadcast buffer creation/removal to all connected clients.
    pub(super) fn mux_host_on_buffer_added(&self, buf_id: BufferId) {
        if let Some(summary) = self.mux_summary_for_id(buf_id)
            && let Some(host) = &self.mux_host
        {
            host.hub.broadcast_all(ServerMsg::BufferAdded { summary });
        }
    }

    pub(super) fn mux_host_on_buffer_removed(&self, buf_id: BufferId) {
        if let Some(host) = &self.mux_host {
            host.sync.lock().unwrap().buffers.remove(&buf_id);
            host.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
        }
    }

    pub(super) fn doc_by_name(&self, name: &str) -> Option<&Document> {
        if self.active.name == name {
            Some(&self.active)
        } else {
            self.inactive.iter().find(|d| d.name == name)
        }
    }

    // ── Foreground request dispatcher ───────────────────────────────────────

    fn handle_mux_host_request(&mut self, req: MuxHostRequest, cx: &mut Context<Self>) {
        match req {
            MuxHostRequest::ListBuffers(reply) => {
                let list = self.mux_list_buffers();
                let _ = reply.send(list);
            }
            MuxHostRequest::Subscribe {
                client_id,
                buf_id,
                last_seen_rev,
                viewport,
                reply,
            } => {
                let res = self.mux_subscribe(client_id, buf_id, last_seen_rev, viewport);
                let _ = reply.send(res);
            }
            MuxHostRequest::ReadBufferBytes {
                buf_id,
                offset,
                len,
                reply,
            } => {
                let res = self.mux_read_buffer_bytes(buf_id, offset, len);
                let _ = reply.send(res);
            }
            MuxHostRequest::ClientMsg {
                client_id,
                perms,
                msg,
                reply,
            } => {
                let res = self.mux_handle_client_msg(client_id, &perms, msg, cx);
                let _ = reply.send(res);
            }
            MuxHostRequest::TermInput { buf_id, bytes } => {
                if let Some(doc) = self.doc_by_id(buf_id) {
                    let name = doc.name.clone();
                    if let Some(tid) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                        .map(|t| t.id)
                    {
                        self.terminal_input(tid, bytes, cx);
                    }
                }
            }
            MuxHostRequest::ClientDisconnected(client_id) => {
                if let Some(host) = &self.mux_host {
                    let mut sync = host.sync.lock().unwrap();
                    for state in sync.buffers.values_mut() {
                        state.term_client_sizes.remove(&client_id);
                    }
                    sync.pending_prompts.retain(|_, (cid, _)| *cid != client_id);
                }
                cx.notify();
            }
            MuxHostRequest::Log(line) => {
                self.append_to_log_buffer("*mux-log*", &line);
            }
        }
    }

    pub(super) fn mux_list_buffers(&self) -> Vec<BufferSummary> {
        let Some(host) = &self.mux_host else {
            return Vec::new();
        };
        let sync = host.sync.lock().unwrap();
        let mut out = Vec::new();
        for doc in std::iter::once(&self.active).chain(self.inactive.iter()) {
            if sync.is_buffer_allowed(doc) {
                out.push(self.mux_summary_of(doc, sync.current_rev(doc.id)));
            }
        }
        out
    }

    fn mux_subscribe(
        &self,
        _client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let host = self
            .mux_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "mux host not active".into()))?;
        let doc = self.doc_by_id(buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        let mut sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }

        let kind = self.buffer_kind_of(doc);
        match kind {
            BufferKind::Text | BufferKind::Special => {
                let state = sync.buf_state(buf_id);
                if let Some(since) = last_seen_rev
                    && let Some(deltas) = state.rev_log.deltas_since(since)
                    && deltas.iter().all(|d| !d.edits.is_empty())
                {
                    return Ok(deltas
                        .into_iter()
                        .map(|d| ServerMsg::TextDelta {
                            buf_id,
                            rev: d.rev,
                            origin_client: d.origin_client,
                            ack_client_op: None,
                            edits: d.edits.clone(),
                        })
                        .collect());
                }
                let rev = state.rev_log.current_rev();
                let meta = build_text_meta(doc);
                let dec = self.build_decorations(doc, &mut sync);
                Ok(vec![ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text: doc.buffer.full_text(),
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                }])
            }
            BufferKind::Terminal => {
                let term = self
                    .terminals
                    .values()
                    .find(|t| t.buffer_name == doc.name)
                    .ok_or((ErrorCode::BufferNotFound, "terminal disappeared".into()))?;
                let snap = snapshot_terminal(term);
                let state = sync.buf_state(buf_id);
                state.last_term_rows = Some(snap.lines.clone());
                let rev = state.rev_log.current_rev();
                Ok(vec![ServerMsg::TermSnapshot {
                    buf_id,
                    rev,
                    snapshot: snap,
                }])
            }
            BufferKind::Grid => {
                let grid = doc
                    .grid
                    .as_ref()
                    .ok_or((ErrorCode::BufferNotFound, "grid disappeared".into()))?;
                let rev = sync.current_rev(buf_id);
                let (sheet, r0, r1, c0, c1) = match viewport {
                    Some(ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    }) => (sheet, row_start, row_end, col_start, col_end),
                    _ => (0, 0, DEFAULT_GRID_ROWS, 0, DEFAULT_GRID_COLS),
                };
                Ok(vec![ServerMsg::GridSnapshot {
                    buf_id,
                    rev,
                    meta: build_grid_meta(grid, doc.modified, doc.read_only),
                    window: build_grid_viewport(grid, sheet, r0, r1, c0, c1),
                }])
            }
            BufferKind::Hex => {
                let hex = doc
                    .hex
                    .as_ref()
                    .ok_or((ErrorCode::BufferNotFound, "hex disappeared".into()))?;
                let rev = sync.current_rev(buf_id);
                let (off, len) = match viewport {
                    Some(ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    }) => (byte_offset, byte_len.min(crate::mux::MAX_EDIT_BYTES)),
                    _ => (0, DEFAULT_HEX_PAGE),
                };
                let total = hex.data.len();
                let s = off.min(total);
                let e = s.saturating_add(len).min(total);
                let bytes_b64 = B64.encode(hex.data.slice(s..e));
                Ok(vec![ServerMsg::HexSnapshot {
                    buf_id,
                    rev,
                    byte_len: total,
                    page_offset: s,
                    bytes_b64,
                }])
            }
        }
    }

    fn mux_read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let host = self
            .mux_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "mux host not active".into()))?;
        let doc = self.doc_by_id(buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !host.sync.lock().unwrap().is_buffer_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(hex) = &doc.hex {
            let total = hex.data.len();
            let s = offset.min(total);
            let e = s.saturating_add(len).min(total);
            return Ok((hex.data.slice(s..e).to_vec(), total));
        }
        let text = doc.buffer.full_text();
        let b = text.as_bytes();
        let s = offset.min(b.len());
        let e = s.saturating_add(len).min(b.len());
        Ok((b[s..e].to_vec(), b.len()))
    }

    fn mux_handle_client_msg(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TextEdit {
                buf_id,
                base_rev,
                client_op_id,
                edits,
            } => self.mux_apply_text_edit(client_id, buf_id, base_rev, client_op_id, &edits, cx),

            ClientMsg::TextUndo { buf_id, redo: _ } => {
                self.mux_apply_selective_undo(client_id, buf_id, cx)
            }

            ClientMsg::UpdateViewport { buf_id, viewport } => {
                match self.mux_subscribe(client_id, buf_id, None, Some(viewport)) {
                    Ok(v) => v,
                    Err((code, message)) => vec![ServerMsg::Error {
                        code,
                        message,
                        client_op_id: None,
                    }],
                }
            }

            ClientMsg::GridOp {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => self.mux_apply_grid_op(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => self.mux_apply_hex_edit(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::TermResize { buf_id, cols, rows } => {
                self.mux_apply_term_resize(client_id, buf_id, cols, rows, cx);
                Vec::new()
            }

            ClientMsg::SpecialAction {
                buf_id,
                action,
                point,
            } => self.mux_apply_special_action(client_id, buf_id, action, point, cx),

            ClientMsg::PromptResponse { prompt_id, answer } => {
                self.mux_handle_prompt_response(client_id, prompt_id, answer, cx);
                Vec::new()
            }

            ClientMsg::SaveBuffer { buf_id } => self.mux_save_buffer_by_id(buf_id, cx),

            ClientMsg::OpenFile { path } => {
                self.find_file(&path, cx);
                Vec::new()
            }

            ClientMsg::KillBuffer { buf_id } => {
                if let Some(name) = self.doc_by_id(buf_id).map(|d| d.name.clone()) {
                    self.kill_buffer_named(&name, cx);
                }
                Vec::new()
            }

            ClientMsg::CompletePath { req_id, prefix } => {
                let entries = file_completions(&prefix);
                vec![ServerMsg::PathCompletions { req_id, entries }]
            }

            ClientMsg::SearchProject {
                req_id,
                query,
                root,
            } => {
                let dir = root.unwrap_or_else(|| self.process_cwd.clone());
                let matches = search_project_files(&dir, &query, 100);
                vec![ServerMsg::SearchResults { req_id, matches }]
            }

            ClientMsg::LspRequest {
                req_id,
                buf_id,
                point,
                kind,
            } => {
                let result = self.mux_handle_lsp_request(buf_id, point, kind);
                vec![ServerMsg::LspResponse { req_id, result }]
            }

            ClientMsg::EvalCommand { command, args } if perms.can_eval_commands => {
                let expr = if args.is_empty() {
                    format!("({command})")
                } else {
                    let quoted: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
                    format!("({command} {})", quoted.join(" "))
                };
                self.run_script(&expr, cx);
                Vec::new()
            }

            _ => Vec::new(),
        }
    }

    // ── Text edits on active OR inactive documents without stealing focus ───

    fn mux_apply_text_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        incoming: &[ByteEdit],
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.mux_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        // Validate permissions + narrow + read-only + rebase edits under lock.
        let rebased = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: Some(client_op_id),
                }];
            };
            let mut sync = sync_arc.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: Some(client_op_id),
                }];
            }
            if doc.read_only {
                return vec![ServerMsg::Error {
                    code: ErrorCode::ReadOnlyOrNarrowed,
                    message: format!("buffer {} is read-only", doc.name),
                    client_op_id: Some(client_op_id),
                }];
            }
            let Some(rebased) = sync
                .buf_state(buf_id)
                .rev_log
                .rebase_edits(base_rev, incoming, client_id)
            else {
                // Base revision fell off the ring — send error + fresh snapshot.
                let mut out = vec![ServerMsg::Error {
                    code: ErrorCode::ResyncRequired,
                    message: "stale base_rev; resyncing snapshot".into(),
                    client_op_id: Some(client_op_id),
                }];
                let rev = sync.current_rev(buf_id);
                let meta = build_text_meta(doc);
                let dec = self.build_decorations(doc, &mut sync);
                out.push(ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text: doc.buffer.full_text(),
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                });
                return out;
            };
            if let Some(narrow) = &doc.narrow {
                for e in &rebased {
                    if e.start < narrow.start || e.end > narrow.end {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::ReadOnlyOrNarrowed,
                            message: "edit falls outside buffer narrowing".into(),
                            client_op_id: Some(client_op_id),
                        }];
                    }
                }
            }
            rebased
        };

        // Apply directly to the target document (active OR inactive!) without
        // disturbing the host user's active buffer or pane focus.
        sync_arc.lock().unwrap().suppress_host_broadcast = true;
        let (applied, inverse) = self.apply_document_text_edits(buf_id, &rebased);
        sync_arc.lock().unwrap().suppress_host_broadcast = false;

        let rev = sync_arc.lock().unwrap().buf_state(buf_id).rev_log.push(
            client_id,
            applied.clone(),
            inverse,
        );

        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: Some(client_op_id),
                edits: applied,
            },
        );
        cx.notify();
        Vec::new()
    }

    fn mux_apply_selective_undo(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.mux_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let undo_edits = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return Vec::new();
            };
            let mut sync = sync_arc.lock().unwrap();
            if !sync.is_buffer_allowed(doc) || doc.read_only {
                return Vec::new();
            }
            sync.buf_state(buf_id)
                .rev_log
                .prepare_selective_undo(client_id)
        };
        let Some(edits) = undo_edits else {
            return Vec::new();
        };

        sync_arc.lock().unwrap().suppress_host_broadcast = true;
        let (applied, inverse) = self.apply_document_text_edits(buf_id, &edits);
        sync_arc.lock().unwrap().suppress_host_broadcast = false;

        let rev = sync_arc.lock().unwrap().buf_state(buf_id).rev_log.push(
            client_id,
            applied.clone(),
            inverse,
        );

        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: None,
                edits: applied,
            },
        );
        cx.notify();
        Vec::new()
    }

    /// Mutate `Document` `buf_id` in place whether it is `self.active` or inside
    /// `self.inactive`, keeping rope, highlighter, overlays, cursor, undo tree,
    /// and narrowing consistent without ever switching active buffers.
    fn apply_document_text_edits(
        &mut self,
        buf_id: BufferId,
        edits: &[ByteEdit],
    ) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
        let is_active = self.active.id == buf_id;
        let Some(doc) = self.doc_by_id_mut(buf_id) else {
            return (Vec::new(), Vec::new());
        };
        let mut applied = Vec::with_capacity(edits.len());
        let mut inverse = Vec::with_capacity(edits.len());

        for e in edits {
            let full = doc.buffer.full_text();
            let s = clamp_char_boundary(&full, e.start);
            let old_end = clamp_char_boundary(&full, e.end).max(s);
            let range: Range<usize> = s..old_end;
            let removed = doc.buffer.slice_to_string(range.clone());

            let positions = doc.highlighter.is_some().then(|| {
                (
                    s,
                    old_end,
                    doc.buffer.point_at(s),
                    doc.buffer.point_at(old_end),
                )
            });
            let removed_newlines =
                doc.buffer.line_index_at_byte(old_end) - doc.buffer.line_index_at_byte(s);

            doc.buffer.replace(range, &e.text);
            doc.modified = true;

            // Shift the document's own selection/cursor past the remote edit.
            let applied_edit = ByteEdit::new(s, old_end, e.text.clone());
            doc.selected_range =
                crate::mux::ot::transform_pos(doc.selected_range.start, &applied_edit, true)
                    ..crate::mux::ot::transform_pos(doc.selected_range.end, &applied_edit, true);

            if let Some(narrow) = &mut doc.narrow {
                let d = applied_edit.delta();
                narrow.end = (narrow.end as isize + d).max(narrow.start as isize) as usize;
            }

            let line_delta = e.text.matches('\n').count() as isize - removed_newlines as isize;
            let start_line = doc.buffer.byte_to_position(s).0;
            doc.overlays
                .adjust_for_edit(s, old_end, e.text.len(), line_delta, start_line, false);

            if let Some((start_byte, old_end_byte, start_point, old_end_point)) = positions {
                let new_end_byte = start_byte + e.text.len();
                let new_end_point = doc.buffer.point_at(new_end_byte);
                if let Some(h) = doc.highlighter.as_mut() {
                    h.apply_edit(&crate::highlight::Edit {
                        start_byte,
                        old_end_byte,
                        new_end_byte,
                        start_point,
                        old_end_point,
                        new_end_point,
                    });
                    h.reparse(doc.buffer.rope());
                }
            }

            let new_end = s + e.text.len();
            applied.push(applied_edit);
            inverse.push(ByteEdit::new(s, new_end, removed));
        }

        if is_active {
            self.lines.clear();
        }
        inverse.reverse();
        (applied, inverse)
    }

    // ── Grid mutations by BufferId + formula recalc ─────────────────────────

    fn mux_apply_grid_op(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: GridMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.mux_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let Some(doc) = self.doc_by_id_mut(buf_id) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: Some(client_op_id),
            }];
        };
        if !sync_arc.lock().unwrap().is_buffer_allowed(doc) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "buffer is private".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        if doc.read_only {
            return vec![ServerMsg::Error {
                code: ErrorCode::ReadOnlyOrNarrowed,
                message: "grid buffer is read-only".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        let Some(grid) = doc.grid.as_deref_mut() else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "buffer is not a grid".into(),
                client_op_id: Some(client_op_id),
            }];
        };

        let sheet_idx: usize;
        let mut changed_coords: Vec<(usize, usize)> = Vec::new();
        let mut invalidate_viewport = false;
        let mut meta_changed = false;

        match op {
            GridMutation::SetCell {
                sheet,
                row,
                col,
                input,
            } => {
                sheet_idx = sheet;
                let stored = if input.starts_with('=') && input.len() > 1 {
                    grid.had_formulas = true;
                    crate::formula::engine::store_formula(&input)
                } else if let Some(escaped) = input.strip_prefix('\'')
                    && escaped.starts_with('=')
                {
                    escaped.to_string()
                } else {
                    input
                };
                grid.wb.set_cell(sheet, row, col, &stored);
                changed_coords.push((row, col));
            }
            GridMutation::ClearRange {
                sheet,
                row_start,
                col_start,
                row_end,
                col_end,
            } => {
                sheet_idx = sheet;
                let mut batch = Vec::new();
                for r in row_start..row_end.min(row_start + 10_000) {
                    for c in col_start..col_end.min(col_start + 256) {
                        batch.push((r, c, String::new()));
                        changed_coords.push((r, c));
                    }
                }
                grid.wb.set_cells(sheet, &batch);
            }
            GridMutation::InsertRows { sheet, at, count } => {
                sheet_idx = sheet;
                grid.wb.insert_rows(sheet, at, count.min(1000));
                invalidate_viewport = true;
                meta_changed = true;
            }
            GridMutation::DeleteRows { sheet, at, count } => {
                sheet_idx = sheet;
                grid.wb.delete_rows(sheet, at, count.min(1000));
                invalidate_viewport = true;
                meta_changed = true;
            }
            GridMutation::InsertCols { sheet, at, count } => {
                sheet_idx = sheet;
                grid.wb.insert_cols(sheet, at, count.min(256));
                invalidate_viewport = true;
                meta_changed = true;
            }
            GridMutation::DeleteCols { sheet, at, count } => {
                sheet_idx = sheet;
                grid.wb.delete_cols(sheet, at, count.min(256));
                invalidate_viewport = true;
                meta_changed = true;
            }
            GridMutation::SortCol {
                sheet,
                col,
                ascending,
            } => {
                sheet_idx = sheet;
                grid.wb
                    .sort_by_column(sheet, col, ascending, grid.wb.header(sheet));
                invalidate_viewport = true;
            }
            GridMutation::SetCellStyle {
                sheet,
                row,
                col,
                style,
            } => {
                sheet_idx = sheet;
                let mut fmt = grid.formats.get(row, col);
                fmt.bold = style.bold;
                fmt.wrap = style.wrap;
                fmt.num = style
                    .num_fmt
                    .as_deref()
                    .and_then(crate::grid::cellfmt::NumCode::intern);
                grid.formats.set(row, col, fmt);
                changed_coords.push((row, col));
            }
            GridMutation::RenameSheet { sheet, name } => {
                sheet_idx = sheet;
                grid.wb.rename_sheet(sheet, &name);
                meta_changed = true;
            }
            GridMutation::AddSheet { .. } | GridMutation::DeleteSheet { .. } => {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: "sheet add/delete requires workbook command".into(),
                    client_op_id: Some(client_op_id),
                }];
            }
        }

        // Recompute formulas if any exist on the sheet, collecting dependent cells.
        if grid.had_formulas || grid.formulas.formula_count() > 0 {
            let src = HostGridSource {
                wb: &grid.wb,
                sheet: sheet_idx,
                others: &grid.xlsx.other_sheets,
            };
            if invalidate_viewport {
                grid.formulas.rebuild(&src);
            } else {
                grid.formulas.cells_changed(&src, &changed_coords);
            }
            grid.formulas.recalc(&src, None);
            let formula_coords: Vec<(usize, usize)> = grid.formulas.positions().collect();
            for coord in formula_coords {
                if !changed_coords.contains(&coord) {
                    changed_coords.push(coord);
                }
            }
        }

        doc.modified = true;
        let modified = doc.modified;
        let read_only = doc.read_only;
        let cells: Vec<WireGridCell> = changed_coords
            .into_iter()
            .map(|(r, c)| wire_grid_cell(grid, sheet_idx, r, c))
            .collect();
        let meta = meta_changed.then(|| build_grid_meta(grid, modified, read_only));

        let rev =
            sync_arc
                .lock()
                .unwrap()
                .buf_state(buf_id)
                .rev_log
                .push(client_id, vec![], vec![]);

        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::GridDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: Some(client_op_id),
                delta: GridAppliedDelta {
                    sheet: sheet_idx,
                    cells,
                    meta,
                    invalidate_viewport,
                },
            },
        );
        cx.notify();
        Vec::new()
    }

    // ── Hex mutations by BufferId ───────────────────────────────────────────

    fn mux_apply_hex_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: HexMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.mux_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let Some(doc) = self.doc_by_id_mut(buf_id) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: Some(client_op_id),
            }];
        };
        if !sync_arc.lock().unwrap().is_buffer_allowed(doc) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "buffer is private".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        if doc.read_only {
            return vec![ServerMsg::Error {
                code: ErrorCode::ReadOnlyOrNarrowed,
                message: "hex buffer is read-only".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        let Some(hex) = doc.hex.as_deref_mut() else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "buffer is not a hex buffer".into(),
                client_op_id: Some(client_op_id),
            }];
        };

        let cursor = hex.view.cursor;
        match &op {
            HexMutation::Overwrite { offset, bytes_b64 } => {
                let Ok(bytes) = B64.decode(bytes_b64) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "invalid base64 in HexMutation::Overwrite".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                if bytes.len() > crate::mux::MAX_EDIT_BYTES {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "hex edit exceeds 16 MiB cap".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let remove = bytes.len().min(hex.data.len().saturating_sub(*offset));
                hex.data.splice(*offset, remove, &bytes, cursor);
            }
            HexMutation::Insert { offset, bytes_b64 } => {
                let Ok(bytes) = B64.decode(bytes_b64) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "invalid base64 in HexMutation::Insert".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                if bytes.len() > crate::mux::MAX_EDIT_BYTES {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "hex edit exceeds 16 MiB cap".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                hex.data.splice(*offset, 0, &bytes, cursor);
            }
            HexMutation::Delete { offset, len } => {
                hex.data.splice(*offset, *len, &[], cursor);
            }
        }
        let new_len = hex.data.len();
        doc.modified = hex.data.modified();

        let rev =
            sync_arc
                .lock()
                .unwrap()
                .buf_state(buf_id)
                .rev_log
                .push(client_id, vec![], vec![]);

        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::HexDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: Some(client_op_id),
                op,
                new_len,
            },
        );
        cx.notify();
        Vec::new()
    }

    // ── Terminal resize with configurable policy ────────────────────────────

    fn mux_apply_term_resize(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.mux_host.as_ref() else {
            return;
        };
        let (policy, target_size) = {
            let mut sync = host.sync.lock().unwrap();
            let policy = sync.resize_policy;
            let state = sync.buf_state(buf_id);
            state
                .term_client_sizes
                .insert(client_id, (cols.max(1), rows.max(1)));
            let target = match policy {
                TerminalResizePolicy::Host => None,
                TerminalResizePolicy::Active => Some((cols.max(1), rows.max(1))),
                TerminalResizePolicy::Smallest => {
                    let min_c = state
                        .term_client_sizes
                        .values()
                        .map(|&(c, _)| c)
                        .min()
                        .unwrap_or(cols.max(1));
                    let min_r = state
                        .term_client_sizes
                        .values()
                        .map(|&(_, r)| r)
                        .min()
                        .unwrap_or(rows.max(1));
                    Some((min_c, min_r))
                }
            };
            (policy, target)
        };
        let _ = policy;
        let Some((c, r)) = target_size else {
            return;
        };
        let Some(name) = self.doc_by_id(buf_id).map(|d| d.name.clone()) else {
            return;
        };
        let cell_w = (f32::from(self.char_width).max(1.0)) as u16;
        let cell_h = (f32::from(self.line_height).max(1.0)) as u16;
        if let Some(term) = self.terminals.values_mut().find(|t| t.buffer_name == name) {
            term.resize(c as usize, r as usize, cell_w, cell_h);
            cx.notify();
        }
    }

    // ── Special buffer actions + non-hijacking prompt forwarding ────────────

    fn mux_apply_special_action(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        action: SpecialInput,
        point: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(target_name) = self.doc_by_id(buf_id).map(|d| d.name.clone()) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: None,
            }];
        };

        // Temporarily swap to target buffer (and restore immediately within the
        // same foreground tick so the host GUI never sees a focus flicker!).
        let prev_active_name = self.active.name.clone();
        let prev_point = self.point();
        let prev_mb_was_none = self.minibuffer.is_none();
        let prev_helm_was_none = self.helm.is_none();
        let swapped = prev_active_name != target_name;

        if swapped {
            if let Some(idx) = self.inactive_index(&target_name) {
                self.activate(idx, false, cx);
            } else {
                return Vec::new();
            }
        }
        let clamped_pt = point.min(self.active.buffer.len());
        self.active.selected_range = clamped_pt..clamped_pt;

        match action {
            SpecialInput::Command { name } => {
                self.run_script(&format!("({name})"), cx);
            }
            SpecialInput::Key { chord } => {
                if let Some(mode_name) = self.active.special.as_deref()
                    && let Some(cmd) = self
                        .keymap
                        .resolve_mode(mode_name, &chord)
                        .map(str::to_string)
                {
                    self.run_script(&format!("({cmd})"), cx);
                }
            }
        }

        // Intercept any minibuffer / Helm prompt opened by the remote action so
        // it never hijacks the host user's GUI!
        let mut replies = Vec::new();
        if prev_mb_was_none
            && let Some(mb) = self.minibuffer.take()
            && let Some(host) = &self.mux_host
        {
            let mut sync = host.sync.lock().unwrap();
            let prompt_id = sync.next_prompt_id;
            sync.next_prompt_id += 1;
            let (kind, callback) = match &mb.purpose {
                MinibufferPurpose::SchemeCallback(cb)
                | MinibufferPurpose::SchemeCompleting(cb)
                | MinibufferPurpose::SchemeCompletingDynamic(cb)
                | MinibufferPurpose::SchemeReadFile(cb) => (PromptKind::Minibuffer, cb.clone()),
                MinibufferPurpose::SchemeYesNo(cb) => (PromptKind::Confirm, cb.clone()),
                _ => (PromptKind::Minibuffer, String::new()),
            };
            if !callback.is_empty() {
                sync.pending_prompts
                    .insert(prompt_id, (client_id, callback));
            }
            replies.push(ServerMsg::PromptRequest {
                prompt_id,
                buf_id,
                kind,
                prompt: mb.prompt.to_string(),
                candidates: Vec::new(),
            });
        }
        if prev_helm_was_none && self.helm.is_some() {
            self.helm = None;
        }

        // Restore host's original active buffer & cursor position.
        if swapped {
            if let Some(idx) = self.inactive_index(&prev_active_name) {
                self.activate(idx, false, cx);
            }
            let p = prev_point.min(self.active.buffer.len());
            self.active.selected_range = p..p;
        }
        cx.notify();
        replies
    }

    fn mux_handle_prompt_response(
        &mut self,
        client_id: ClientId,
        prompt_id: u64,
        answer: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.mux_host else {
            return;
        };
        let entry = host.sync.lock().unwrap().pending_prompts.remove(&prompt_id);
        let Some((expected_client, callback)) = entry else {
            return;
        };
        if expected_client != client_id || callback.is_empty() {
            return;
        }
        if let Some(ans) = answer {
            self.run_script(&format!("({callback} {ans:?})"), cx);
        }
    }

    // ── Save any buffer by BufferId without stealing host focus ─────────────

    fn mux_save_buffer_by_id(
        &mut self,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(doc) = self.doc_by_id(buf_id) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: None,
            }];
        };
        let Some(path) = doc.path.clone() else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("buffer {} has no file path", doc.name),
                client_op_id: None,
            }];
        };
        let bytes = match doc.save_bytes() {
            Ok(b) => b,
            Err(e) => {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Internal,
                    message: format!("save failed: {e}"),
                    client_op_id: None,
                }];
            }
        };
        if let Err(e) = std::fs::write(&path, &bytes) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: format!("write {}: {e}", path.display()),
                client_op_id: None,
            }];
        }
        if let Some(doc) = self.doc_by_id_mut(buf_id) {
            doc.mark_saved();
        }
        if let Some(summary) = self.mux_summary_for_id(buf_id)
            && let Some(host) = &self.mux_host
        {
            host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
        cx.notify();
        Vec::new()
    }

    // ── Host-side LSP diagnostics / hover fallback ──────────────────────────

    fn mux_handle_lsp_request(
        &self,
        buf_id: BufferId,
        point: usize,
        kind: RemoteLspKind,
    ) -> RemoteLspResult {
        let Some(doc) = self.doc_by_id(buf_id) else {
            return RemoteLspResult::Error {
                message: "buffer not found".into(),
            };
        };
        match kind {
            RemoteLspKind::Hover => {
                let uri = document_uri(doc);
                let (line, _) = doc.buffer.byte_to_position(point.min(doc.buffer.len()));
                let diags: Vec<String> = self
                    .diagnostics
                    .get(&uri)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.start.line <= line && line <= d.end.line)
                    .map(|d| d.message.clone())
                    .collect();
                RemoteLspResult::Hover {
                    text: (!diags.is_empty()).then(|| diags.join("\n")),
                }
            }
            RemoteLspKind::Complete => RemoteLspResult::Completions { items: Vec::new() },
            RemoteLspKind::Definition | RemoteLspKind::References => RemoteLspResult::Locations {
                locations: Vec::new(),
            },
            RemoteLspKind::CodeAction => RemoteLspResult::Actions { titles: Vec::new() },
            RemoteLspKind::Rename { .. } => RemoteLspResult::Renamed { files_changed: 0 },
        }
    }

    // ── Decoration & Blob serialization ─────────────────────────────────────

    fn build_decorations(&self, doc: &Document, sync: &mut HostSyncStore) -> DecorationState {
        let mut line_images = Vec::new();
        for (&line, (path, width)) in &doc.line_images {
            if let Ok(bytes) = std::fs::read(path) {
                let sha = hex::encode(Sha256::digest(&bytes));
                sync.blobs.entry(sha.clone()).or_insert(bytes);
                line_images.push(WireLineImage {
                    line,
                    sha256: sha,
                    width: *width,
                });
            }
        }
        let uri = document_uri(doc);
        let diagnostics = self
            .diagnostics
            .get(&uri)
            .map(|list| {
                list.iter()
                    .map(|d| WireDiagnostic {
                        start_line: d.start.line,
                        start_col: d.start.character,
                        end_line: d.end.line,
                        end_col: d.end.character,
                        severity: match d.severity {
                            crate::lsp::Severity::Error => 1,
                            crate::lsp::Severity::Warning => 2,
                            crate::lsp::Severity::Info => 3,
                            crate::lsp::Severity::Hint => 4,
                        },
                        message: d.message.clone(),
                        source: None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        DecorationState {
            line_faces: doc
                .line_faces
                .iter()
                .map(|(&l, f)| (l, f.to_string()))
                .collect(),
            line_icons: doc
                .line_icons
                .iter()
                .map(|(&l, icons)| {
                    (
                        l,
                        icons
                            .iter()
                            .map(|(col, asset, tint)| {
                                (
                                    *col,
                                    asset.to_string(),
                                    tint.as_ref().map(|t| t.to_string()),
                                )
                            })
                            .collect(),
                    )
                })
                .collect(),
            gutter_dots: doc
                .gutter_dots
                .iter()
                .map(|(&l, f)| (l, f.to_string()))
                .collect(),
            diff_marks: doc
                .diff_marks
                .iter()
                .map(|(&l, m)| {
                    let s = match m {
                        DiffMark::Added => "added",
                        DiffMark::Modified => "modified",
                        DiffMark::Removed => "removed",
                    };
                    (l, s.to_string())
                })
                .collect(),
            line_images,
            overlay_faces: doc
                .overlays
                .faces
                .iter()
                .map(|(r, f)| (r.start, r.end, f.to_string()))
                .collect(),
            hidden_ranges: doc
                .overlays
                .hidden
                .iter()
                .map(|r| (r.start, r.end))
                .collect(),
            folds: doc
                .overlays
                .folds
                .iter()
                .map(|r| (r.start, r.end))
                .collect(),
            suffixes: doc
                .overlays
                .suffixes
                .iter()
                .map(|(&l, (t, f))| (l, (t.to_string(), f.to_string())))
                .collect(),
            indents: doc.overlays.indents.clone(),
            scales: doc.overlays.scales.clone(),
            fold_markers: doc.overlays.fold_markers.clone(),
            diagnostics,
        }
    }
}

// ── Pure helpers ────────────────────────────────────────────────────────────

fn build_text_meta(doc: &Document) -> TextMeta {
    TextMeta {
        name: doc.name.clone(),
        path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        major_mode: doc.modes.major().to_string(),
        minor_modes: doc
            .modes
            .minor_names()
            .into_iter()
            .map(str::to_string)
            .collect(),
        modified: doc.modified,
        read_only: doc.read_only,
        special_mode: doc.special.clone(),
        narrow: doc.narrow.as_ref().map(|r| (r.start, r.end)),
        locals: doc.locals.clone(),
    }
}

fn snapshot_terminal(term: &Terminal) -> WireTermSnapshot {
    let snap = term.snapshot(0xdddddd, 0x1e1e1e, &crate::terminal::DEFAULT_ANSI16);
    let mut by_row: Vec<Vec<crate::terminal::TermCell>> =
        (0..snap.rows).map(|_| Vec::new()).collect();
    for cell in snap.cells {
        if cell.row < by_row.len() {
            by_row[cell.row].push(cell);
        }
    }
    let mut lines = Vec::with_capacity(snap.rows);
    for (r, mut cells) in by_row.into_iter().enumerate() {
        cells.sort_by_key(|c| c.col);
        let mut runs: Vec<WireTermRun> = Vec::new();
        let mut col_cursor = 0usize;
        for c in cells {
            if c.col > col_cursor {
                let pad = " ".repeat(c.col - col_cursor);
                push_term_run(&mut runs, &pad, None, None, 0);
            }
            let flags =
                (u8::from(c.bold)) | (u8::from(c.italic) << 1) | (u8::from(c.underline) << 2);
            let mut s = String::new();
            s.push(c.ch);
            push_term_run(&mut runs, &s, Some(c.fg), c.bg, flags);
            col_cursor = c.col + if c.wide { 2 } else { 1 };
        }
        lines.push(WireTermRow { row: r, runs });
    }
    let (cursor_col, cursor_row, cursor_visible) = match snap.cursor {
        Some(c) => (c.col as u16, c.row as u16, true),
        None => (0, 0, false),
    };
    WireTermSnapshot {
        cols: snap.cols as u16,
        rows: snap.rows as u16,
        cursor_col,
        cursor_row,
        cursor_visible,
        title: term.title.clone(),
        exited: term.exited,
        lines,
    }
}

fn push_term_run(
    runs: &mut Vec<WireTermRun>,
    text: &str,
    fg: Option<u32>,
    bg: Option<u32>,
    flags: u8,
) {
    if let Some(last) = runs.last_mut()
        && last.fg == fg
        && last.bg == bg
        && last.flags == flags
    {
        last.text.push_str(text);
        return;
    }
    runs.push(WireTermRun {
        text: text.to_string(),
        fg,
        bg,
        flags,
    });
}

fn diff_term_rows(prev: Option<&[WireTermRow]>, next: &[WireTermRow]) -> Vec<WireTermRow> {
    let Some(prev) = prev else {
        return next.to_vec();
    };
    next.iter()
        .enumerate()
        .filter(|(i, row)| prev.get(*i) != Some(*row))
        .map(|(_, row)| row.clone())
        .collect()
}

struct HostGridSource<'a> {
    wb: &'a crate::grid::model::Workbook,
    sheet: usize,
    others: &'a HashMap<String, crate::formula::engine::SheetValues>,
}

impl crate::formula::engine::Source for HostGridSource<'_> {
    fn text(&self, row: usize, col: usize) -> &str {
        self.wb.cell(self.sheet, row, col)
    }
    fn extent(&self) -> (usize, usize) {
        (self.wb.used_rows(self.sheet), self.wb.used_cols(self.sheet))
    }
    fn other_sheet(&self, lower_name: &str) -> Option<&crate::formula::engine::SheetValues> {
        self.others.get(lower_name)
    }
    fn for_each_in_column(
        &self,
        col: usize,
        rows: std::ops::Range<usize>,
        f: &mut dyn FnMut(usize, &str),
    ) {
        self.wb.for_each_in_column(self.sheet, col, rows, |r, s| {
            f(r, s);
        });
    }
}

fn build_grid_meta(grid: &grid::GridDoc, modified: bool, read_only: bool) -> GridMeta {
    let sheet_count = grid.wb.sheets().len();
    let sheets = (0..sheet_count)
        .map(|i| GridSheetMeta {
            name: grid.wb.sheet(i).name.clone(),
            rows: grid.wb.used_rows(i),
            cols: grid.wb.used_cols(i),
            frozen_rows: grid.view.frozen_rows,
            frozen_cols: grid.view.frozen_cols,
            col_widths: HashMap::new(),
        })
        .collect();
    GridMeta {
        active_sheet: grid.xlsx.sheet,
        sheets,
        modified,
        read_only,
    }
}

fn wire_grid_cell(grid: &grid::GridDoc, sheet: usize, row: usize, col: usize) -> WireGridCell {
    let raw_stored = grid.wb.cell(sheet, row, col);
    let raw_shown = crate::formula::engine::display_text(raw_stored);
    let display = if let Some(shown) = grid.formulas.shown(row, col) {
        shown.to_string()
    } else if let Some(val) = grid.formulas.result(row, col) {
        val.to_string()
    } else {
        raw_shown.to_string()
    };
    let raw = (display != raw_shown).then(|| raw_shown.to_string());
    let f = grid.formats.get(row, col);
    let style = (f != crate::grid::cellfmt::CellFmt::default()).then(|| WireCellStyle {
        bold: f.bold,
        fg: f.text.and_then(|i| {
            crate::grid::cellfmt::ARGB
                .get(i as usize)
                .map(|&c| c & 0x00FF_FFFF)
        }),
        bg: f.fill.and_then(|i| {
            crate::grid::cellfmt::ARGB
                .get(i as usize)
                .map(|&c| c & 0x00FF_FFFF)
        }),
        num_fmt: f.num.map(|n| n.code().to_string()),
        wrap: f.wrap,
    });
    WireGridCell {
        row,
        col,
        display,
        raw,
        style,
    }
}

fn build_grid_viewport(
    grid: &grid::GridDoc,
    sheet: usize,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
) -> GridViewportData {
    let max_r = grid.wb.used_rows(sheet).min(row_end);
    let max_c = grid.wb.used_cols(sheet).min(col_end);
    let mut cells = Vec::new();
    for r in row_start..max_r {
        for c in col_start..max_c {
            let cell = wire_grid_cell(grid, sheet, r, c);
            if !cell.display.is_empty() || cell.raw.is_some() || cell.style.is_some() {
                cells.push(cell);
            }
        }
    }
    GridViewportData {
        sheet,
        row_start,
        row_end: max_r,
        col_start,
        col_end: max_c,
        cells,
    }
}

fn search_project_files(root: &str, query: &str, max_hits: usize) -> Vec<SearchHit> {
    if query.is_empty() {
        return Vec::new();
    }
    let Ok(matcher) = grep_regex::RegexMatcher::new(query) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    let mut searcher = grep_searcher::Searcher::new();
    for entry in ignore::WalkBuilder::new(root).build().flatten() {
        if hits.len() >= max_hits {
            break;
        }
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path_str = entry.path().to_string_lossy().into_owned();
        let _ = searcher.search_path(
            &matcher,
            entry.path(),
            grep_searcher::sinks::UTF8(|line_num, line| {
                if hits.len() < max_hits {
                    hits.push(SearchHit {
                        path: path_str.clone(),
                        line: (line_num as usize).saturating_sub(1),
                        col: 0,
                        text: line.trim_end_matches(['\r', '\n']).to_string(),
                    });
                }
                Ok(hits.len() < max_hits)
            }),
        );
    }
    hits
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, TcpStream};

    use gpui::TestAppContext;
    use rustls::StreamOwned;
    use rustls::pki_types::ServerName;

    use super::*;
    use crate::mux::transport::local_https::{LocalHttpsTransport, client_tls_config};

    fn connect_ws(
        addr: std::net::SocketAddr,
        fp: &str,
        token: &str,
    ) -> tungstenite::WebSocket<StreamOwned<rustls::ClientConnection, TcpStream>> {
        let cfg = client_tls_config(Some(fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let req = tungstenite::http::Request::builder()
            .uri(format!("wss://localhost:{}/v1/mux", addr.port()))
            .header("Host", format!("localhost:{}", addr.port()))
            .header("Authorization", format!("Bearer {token}"))
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header(
                "Sec-WebSocket-Key",
                tungstenite::handshake::client::generate_key(),
            )
            .body(())
            .unwrap();
        let (mut ws, _) = tungstenite::client(req, tls).unwrap();
        ws.send(tungstenite::Message::Text(
            serde_json::to_string(&ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "test-client".into(),
                capabilities: vec![],
            })
            .unwrap()
            .into(),
        ))
        .unwrap();
        let _ = ws.read().unwrap(); // Welcome
        ws
    }

    #[gpui::test]
    fn host_multiplexes_inactive_text_grid_hex_and_excludes_secrets(cx: &mut TestAppContext) {
        test_context(cx);
        let editor = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        let (text_id, grid_id, hex_id) = editor.update(cx, |e, cx| {
            // Open a secret buffer that MUST be excluded from mux.
            e.switch_to_doc(make_document("*authinfo*".into(), None, "secret-pass"));
            // Open a text buffer, a grid buffer, a hex buffer, and finally focus another buffer.
            let text_doc = make_document("notes.txt".into(), None, "hello world");
            let text_id = text_doc.id;
            e.switch_to_doc(text_doc);

            let wb = crate::grid::model::Workbook::from_cells(
                "Sheet1",
                vec![
                    (0, 0, "10".into()),
                    (1, 0, "20".into()),
                    (2, 0, crate::formula::engine::store_formula("=SUM(A1:A2)")),
                ],
            );
            let mut gdoc = make_document("sheet.csv".into(), None, "");
            let mut gd = grid::GridDoc::new(wb, Some("csv".into()), 0, &e.grid_ui.opts);
            gd.had_formulas = true;
            let src = HostGridSource {
                wb: &gd.wb,
                sheet: 0,
                others: &gd.xlsx.other_sheets,
            };
            gd.formulas.rebuild(&src);
            gd.formulas.recalc(&src, None);
            gdoc.grid = Some(Box::new(gd));
            let grid_id = gdoc.id;
            e.switch_to_doc(gdoc);

            let mut hdoc = make_document("bin.dat".into(), None, "");
            hdoc.hex = Some(Box::new(hexbuf::HexDoc::new(vec![0xDE, 0xAD, 0xBE, 0xEF])));
            let hex_id = hdoc.id;
            e.switch_to_doc(hdoc);

            // Host focuses a completely different active buffer (`host.rs`) so
            // notes.txt, sheet.csv, and bin.dat are ALL inactive!
            e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));

            e.start_mux_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t1".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            (text_id, grid_id, hex_id)
        });

        // Drive client operations on a background thread while pumping GPUI's foreground executor!
        let fp_c = fp.clone();
        let client_thread = std::thread::spawn(move || {
            let mut ws = connect_ws(addr, &fp_c, "t1");

            // 1. ListBuffers must omit *authinfo* and include notes.txt, sheet.csv, bin.dat, host.rs.
            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::ListBuffers)
                    .unwrap()
                    .into(),
            ))
            .unwrap();
            let bl: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            let ServerMsg::BufferList { buffers } = bl else {
                panic!("expected BufferList, got {bl:?}");
            };
            assert!(
                !buffers.iter().any(|b| b.name == "*authinfo*"),
                "*authinfo* must be excluded by default"
            );
            assert!(
                buffers
                    .iter()
                    .any(|b| b.buf_id == text_id && b.kind == BufferKind::Text)
            );
            assert!(
                buffers
                    .iter()
                    .any(|b| b.buf_id == grid_id && b.kind == BufferKind::Grid)
            );
            assert!(
                buffers
                    .iter()
                    .any(|b| b.buf_id == hex_id && b.kind == BufferKind::Hex)
            );

            // 2. Subscribe & edit inactive text buffer `notes.txt`.
            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: text_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let snap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(
                snap,
                ServerMsg::TextSnapshot { ref text, .. } if text == "hello world"
            ));

            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::TextEdit {
                    buf_id: text_id,
                    base_rev: 0,
                    client_op_id: 1,
                    edits: vec![ByteEdit::new(11, 11, "!")],
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let delta: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(
                delta,
                ServerMsg::TextDelta {
                    rev: 1,
                    ack_client_op: Some(1),
                    ..
                }
            ));

            // 3. Subscribe & edit inactive Grid buffer (`A1` = 100 -> `=SUM(A1:A2)` becomes 120!).
            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: grid_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let gsnap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(gsnap, ServerMsg::GridSnapshot { .. }));

            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::GridOp {
                    buf_id: grid_id,
                    base_rev: 0,
                    client_op_id: 2,
                    op: GridMutation::SetCell {
                        sheet: 0,
                        row: 0,
                        col: 0,
                        input: "100".into(),
                    },
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let gdelta: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            let ServerMsg::GridDelta { delta, .. } = gdelta else {
                panic!("expected GridDelta, got {gdelta:?}");
            };
            assert!(
                delta
                    .cells
                    .iter()
                    .any(|c| c.row == 2 && c.col == 0 && c.display == "120"),
                "formula cell A3 should recalculate to 120: {delta:?}"
            );

            // 4. Subscribe & overwrite byte 0 of inactive Hex buffer (`0xDE` -> `0xCA`).
            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: hex_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let hsnap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(hsnap, ServerMsg::HexSnapshot { byte_len: 4, .. }));

            ws.send(tungstenite::Message::Text(
                serde_json::to_string(&ClientMsg::HexEdit {
                    buf_id: hex_id,
                    base_rev: 0,
                    client_op_id: 3,
                    op: HexMutation::Overwrite {
                        offset: 0,
                        bytes_b64: B64.encode([0xCA]),
                    },
                })
                .unwrap()
                .into(),
            ))
            .unwrap();
            let hdelta: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(
                hdelta,
                ServerMsg::HexDelta {
                    new_len: 4,
                    ack_client_op: Some(3),
                    ..
                }
            ));

            let _ = ws.close(None);
        });

        // Pump GPUI foreground while client thread runs.
        while !client_thread.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        client_thread.join().unwrap();

        // Verify host state: active buffer is STILL `host.rs` untouched, while
        // all three inactive buffers reflect the remote edits!
        editor.update(cx, |e, cx| {
            assert_eq!(e.active.name, "host.rs");
            assert_eq!(e.active.buffer.full_text(), "fn main() {}");
            assert_eq!(
                e.doc_by_id(text_id).unwrap().buffer.full_text(),
                "hello world!"
            );
            assert_eq!(
                e.doc_by_id(hex_id)
                    .unwrap()
                    .hex
                    .as_ref()
                    .unwrap()
                    .data
                    .bytes(),
                &[0xCA, 0xAD, 0xBE, 0xEF]
            );
            e.stop_mux_host("test done", cx);
        });
    }
}
