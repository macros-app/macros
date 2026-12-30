//! Multiplexed HTTPS + WebSocket server (`MultiplexerServer`).
//!
//! Serves both REST endpoints (`/v1/health`, `/v1/session`, `/v1/buffers`,
//! `/v1/buffers/{id}/bytes`, `/v1/blobs/{sha256}`, `/v1/pair/exchange`) and
//! the multiplexed WebSocket endpoint (`/v1/multiplexer`) over any [`MultiplexerTransport`].
//!
//! Backpressure guarantee: the host editor never blocks on network writes. Each
//! connected client has a bounded outbound queue ([`CLIENT_QUEUE_CAP`]) drained
//! by its own connection thread; if a slow client's queue fills, transient
//! frames (`TermOutput`, `DecorationsDelta`, `PresenceUpdate`) are coalesced
//! and persistent delta overflows cleanly disconnect the client with
//! [`ErrorCode::SlowConsumer`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use net::ws::{self, Message, Role, WebSocket, WsConfig, WsError};
use sha2::Digest as _;

use super::config::format_pair_uri;
use super::protocol::{
    BIN_TAG_TERM_INPUT, BufferSummary, ClientMsg, CursorState, ErrorCode, PairExchangeRequest,
    PairExchangeResponse, ServerMsg, SessionInfo, SpecialInput, UploadResponse, ViewportHint,
    WireTabGroup, WireTermDelta, WireThemePalette, decode_binary_frame, encode_server_ws_message,
};
use super::tokens::PairedTokenStore;
use super::transport::{
    AuthPolicy, MultiplexerStream, MultiplexerTransport, PeerIdentity, TransportStatus,
};
use super::{
    AccessLevel, BufferId, CLIENT_QUEUE_CAP, ClientId, MAX_CLIENTS, MAX_EDIT_BYTES, MAX_HTTP_HEAD,
    MAX_UPLOAD_BYTES, PROTOCOL_MIN_VERSION, PROTOCOL_VERSION, PeerPermissions, constant_time_eq,
    multiplexer_cache_dir, random_hex, random_pair_code, write_bytes_atomic_private,
};

/// Default lifetime of a single-use pairing code generated in `*multiplexer*` (5 min).
pub const PAIRING_CODE_TTL: Duration = Duration::from_secs(300);
/// Auto-revoke an active pairing code after this many failed guess attempts.
const MAX_PAIRING_ATTEMPTS: u32 = 5;
/// Maximum number of concurrent in-flight connection handler threads.
const MAX_INFLIGHT_CONNS: usize = MAX_CLIENTS * 2 + 16;
/// Maximum number of sub-edits allowed in a single `TextEdit` batch.
const MAX_EDITS_PER_BATCH: usize = 4096;

/// Metadata about a connected client, shown in `*multiplexer*` (`Connected clients`).
#[derive(Debug, Clone)]
pub struct ConnectedClientInfo {
    pub client_id: ClientId,
    pub client_name: String,
    pub peer_label: String,
    pub permissions: PeerPermissions,
    pub subscribed_buffers: Vec<BufferId>,
    pub connected_since: Instant,
}

/// An active single-use pairing code held on the host.
#[derive(Debug, Clone)]
pub struct ActivePairing {
    pub code: String,
    pub uri: String,
    pub expires_at: Instant,
    /// Temporary or host bearer token issued when this code is redeemed.
    pub granted_token: Option<String>,
    pub level: AccessLevel,
}

struct PairingState {
    active: Option<ActivePairing>,
    failed_attempts: u32,
}

/// Thread-safe store of active single-use pairing codes with brute-force lockout.
pub struct PairingStore {
    inner: Mutex<PairingState>,
}

impl Default for PairingStore {
    fn default() -> Self {
        Self {
            inner: Mutex::new(PairingState {
                active: None,
                failed_attempts: 0,
            }),
        }
    }
}

impl PairingStore {
    /// Generate a fresh single-use pairing code (replacing any previous code).
    pub fn generate(
        &self,
        authority: &str,
        cert_fingerprint: Option<&str>,
        granted_token: Option<String>,
        level: AccessLevel,
    ) -> Result<ActivePairing, String> {
        let code = random_pair_code()?;
        let uri = format_pair_uri(authority, &code, cert_fingerprint);
        let pairing = ActivePairing {
            code,
            uri,
            expires_at: Instant::now() + PAIRING_CODE_TTL,
            granted_token,
            level,
        };
        let mut guard = self.inner.lock().unwrap();
        guard.active = Some(pairing.clone());
        guard.failed_attempts = 0;
        Ok(pairing)
    }

    pub fn active(&self) -> Option<ActivePairing> {
        let mut guard = self.inner.lock().unwrap();
        if let Some(p) = guard.active.as_ref()
            && Instant::now() >= p.expires_at
        {
            guard.active = None;
            guard.failed_attempts = 0;
        }
        guard.active.clone()
    }

    pub fn revoke(&self) {
        let mut guard = self.inner.lock().unwrap();
        guard.active = None;
        guard.failed_attempts = 0;
    }

    /// Atomically validate and consume `code` (single-use; auto-revokes after
    /// [`MAX_PAIRING_ATTEMPTS`] wrong guesses).
    pub fn redeem(&self, code: &str) -> Result<ActivePairing, &'static str> {
        let mut guard = self.inner.lock().unwrap();
        let Some(active) = guard.active.as_ref() else {
            return Err("no active pairing code");
        };
        if Instant::now() >= active.expires_at {
            guard.active = None;
            guard.failed_attempts = 0;
            return Err("pairing code expired");
        }
        let normalized_got = code.trim().to_ascii_uppercase();
        if !constant_time_eq(active.code.as_bytes(), normalized_got.as_bytes()) {
            guard.failed_attempts += 1;
            if guard.failed_attempts >= MAX_PAIRING_ATTEMPTS {
                guard.active = None;
                guard.failed_attempts = 0;
                return Err("pairing code revoked after too many failed attempts");
            }
            return Err("invalid pairing code");
        }
        guard.failed_attempts = 0;
        Ok(guard.active.take().unwrap())
    }
}

/// Host editor interface consumed by [`MultiplexerServer`] (implemented in
/// `src/editor/multiplexer_host.rs` in Phase 2, and mocked cleanly in unit tests).
pub trait MultiplexerBackend: Send + Sync + 'static {
    fn session_id(&self) -> String;
    fn host_name(&self) -> String;
    fn cwd(&self) -> String;
    fn capabilities(&self) -> Vec<String> {
        vec![
            "text".into(),
            "special".into(),
            "terminal".into(),
            "term_paste".into(),
            "term_rich".into(),
            "term_scrollback".into(),
            "spawn_terminal".into(),
            "magit".into(),
            "uploads".into(),
            "prose_images".into(),
            "grid".into(),
            "hex".into(),
            "lsp".into(),
            "prompts".into(),
            "transients".into(),
            "tab_groups".into(),
            "close_tab_group".into(),
            "syntax_highlights".into(),
            "term_notifications".into(),
            "redo".into(),
            "commands".into(),
            "directory".into(),
            "suspend_resume".into(),
            "batch_subscribe".into(),
            "deflate".into(),
        ]
    }
    /// Active host theme palette, if this host owns a GUI theme (sent to
    /// clients that advertise the `"theme"` capability in `Hello`).
    fn theme_palette(&self) -> Option<WireThemePalette> {
        None
    }
    fn list_buffers(&self) -> Vec<BufferSummary>;
    /// Current host workspace tab groups and their split-pane layouts.
    fn list_tab_groups(&self) -> Vec<WireTabGroup> {
        Vec::new()
    }
    /// Atomically snapshot both buffers and workspace tab groups together.
    fn list_buffers_and_tab_groups(&self) -> (Vec<BufferSummary>, Vec<WireTabGroup>) {
        (self.list_buffers(), self.list_tab_groups())
    }
    /// Subscribe `client_id` to `buf_id` and return the initial snapshot (or
    /// incremental catch-up frames if `last_seen_rev` is in the revision ring).
    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)>;
    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)>;
    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>>;
    /// Stage a file uploaded via `POST /v1/uploads` on the host filesystem.
    fn stage_upload(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        let uploads_dir = multiplexer_cache_dir().join("uploads");
        stage_upload_in_dir(&uploads_dir, filename, bytes)
    }
    /// Upload an image attached to `buf_id` (e.g. a Writer buffer dropped image):
    /// saved buffers place the image beside the document (relative `assets/`),
    /// while unsaved buffers stage it under `uploads/` for relocation on save.
    fn upload_buffer_image(
        &self,
        _buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        self.stage_upload(filename, bytes)
    }
    /// Handle an authenticated client message (edits, viewport updates, LSP,
    /// special actions, save, open, etc.). Direct replies to this client are
    /// returned; broadcasts to all subscribers are pushed via [`MultiplexerHub`].
    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg>;
    /// Handle raw binary PTY input bytes (`BIN_TAG_TERM_INPUT`).
    fn handle_term_input(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    );
    fn on_client_unsubscribed(&self, _client_id: ClientId, _buf_id: BufferId) {}
    /// Called when a client sends `ClientMsg::Suspend` (e.g. mobile app entering
    /// background), allowing the host to release its terminal resize claims.
    fn on_client_suspended(&self, _client_id: ClientId) {}
    fn on_client_disconnected(&self, client_id: ClientId);
    /// Optional notification hook fired when host status changes (e.g. client
    /// connects/disconnects or a pairing code is redeemed) so UI surfaces can refresh.
    fn on_status_changed(&self) {}
    fn log(&self, line: String);
}

/// Merge a newer incremental terminal delta into an older queued delta so
/// coalescing under backpressure never drops earlier dirty rows.
fn merge_term_deltas(older: &mut WireTermDelta, newer: WireTermDelta) {
    let mut rows: HashMap<usize, super::protocol::WireTermRow> =
        older.dirty_rows.drain(..).map(|r| (r.row, r)).collect();
    for r in newer.dirty_rows {
        rows.insert(r.row, r);
    }
    let mut merged: Vec<_> = rows
        .into_values()
        .filter(|r| r.row < newer.rows as usize)
        .collect();
    merged.sort_by_key(|r| r.row);
    older.dirty_rows = merged;
    older.cols = newer.cols;
    older.rows = newer.rows;
    older.cursor_col = newer.cursor_col;
    older.cursor_row = newer.cursor_row;
    older.cursor_visible = newer.cursor_visible;
    older.cursor_shape = newer.cursor_shape;
    older.modes = newer.modes;
    if newer.cwd.is_some() {
        older.cwd = newer.cwd;
    }
    older.scrollback_count = newer.scrollback_count;
    if newer.prompt_marks.is_some() {
        older.prompt_marks = newer.prompt_marks;
    }
    if newer.images.is_some() {
        older.images = newer.images;
    }
}

/// Bounded per-client outbound queue with coalescing for transient frames.
pub(crate) struct ClientOutbox {
    queue: Mutex<OutboxInner>,
}

struct OutboxInner {
    frames: VecDeque<ServerMsg>,
    closed: bool,
    slow_consumer: bool,
}

impl ClientOutbox {
    fn new() -> Self {
        Self {
            queue: Mutex::new(OutboxInner {
                frames: VecDeque::with_capacity(64),
                closed: false,
                slow_consumer: false,
            }),
        }
    }

    /// Enqueue `msg` without ever blocking the caller. Coalesces transient
    /// frames for the same `buf_id` when the queue is under pressure.
    fn try_push(&self, msg: ServerMsg) -> bool {
        let mut inner = self.queue.lock().unwrap();
        if inner.closed {
            return false;
        }
        // Coalesce latest-wins frames (`PresenceUpdate`, `DecorationsDelta`,
        // `TabGroupsUpdated`, `ThemePalette`, `SyntaxHighlights`) and merge
        // incremental `TermOutput` rows when queued ahead.
        match msg {
            ServerMsg::TabGroupsUpdated { .. } => {
                if let Some(i) = inner
                    .frames
                    .iter()
                    .rposition(|m| matches!(m, ServerMsg::TabGroupsUpdated { .. }))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::ThemePalette { .. } => {
                if let Some(i) = inner
                    .frames
                    .iter()
                    .rposition(|m| matches!(m, ServerMsg::ThemePalette { .. }))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::SyntaxHighlights {
                buf_id,
                range_start,
                range_end,
                ..
            } => {
                // Replace a superseded highlight frame for the same buffer while
                // keeping the new frame at the tail so causal ordering after any
                // intervening `TextDelta` is preserved.
                if let Some(i) = inner.frames.iter().rposition(|m| {
                    matches!(
                        m,
                        ServerMsg::SyntaxHighlights {
                            buf_id: b,
                            range_start: s,
                            range_end: e,
                            ..
                        } if *b == buf_id && *s >= range_start && *e <= range_end
                    )
                }) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TextSnapshot { buf_id: b, .. } if *b == buf_id))
                {
                    inner.frames.remove(i);
                    inner.frames.push_back(msg);
                    return true;
                }
            }
            ServerMsg::PresenceUpdate { buf_id, .. } => {
                if let Some(i) = inner.frames.iter().position(
                    |m| matches!(m, ServerMsg::PresenceUpdate { buf_id: b, .. } if *b == buf_id),
                ) {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::DecorationsDelta { buf_id, .. } => {
                if let Some(i) = inner.frames.iter().rposition(
                    |m| matches!(m, ServerMsg::DecorationsDelta { buf_id: b, .. } if *b == buf_id),
                ) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TextSnapshot { buf_id: b, .. } if *b == buf_id))
                {
                    inner.frames[i] = msg;
                    return true;
                }
            }
            ServerMsg::TermOutput {
                buf_id,
                rev,
                delta,
                title,
                exited,
            } if inner.frames.len() >= CLIENT_QUEUE_CAP / 2 => {
                if let Some(i) = inner.frames.iter().rposition(
                    |m| matches!(m, ServerMsg::TermOutput { buf_id: b, .. } if *b == buf_id),
                ) && !inner
                    .frames
                    .iter()
                    .skip(i + 1)
                    .any(|m| matches!(m, ServerMsg::TermSnapshot { buf_id: b, .. } if *b == buf_id))
                    && let ServerMsg::TermOutput {
                        rev: ref mut older_rev,
                        delta: ref mut older,
                        title: ref mut older_title,
                        exited: ref mut older_exited,
                        ..
                    } = inner.frames[i]
                {
                    merge_term_deltas(older, delta);
                    *older_rev = rev;
                    if title.is_some() {
                        *older_title = title;
                    }
                    *older_exited |= exited;
                    return true;
                }
                if inner.frames.len() >= CLIENT_QUEUE_CAP {
                    inner.slow_consumer = true;
                    inner.closed = true;
                    return false;
                }
                inner.frames.push_back(ServerMsg::TermOutput {
                    buf_id,
                    rev,
                    delta,
                    title,
                    exited,
                });
                return true;
            }
            _ => {}
        }
        if inner.frames.len() >= CLIENT_QUEUE_CAP {
            inner.slow_consumer = true;
            inner.closed = true;
            return false;
        }
        inner.frames.push_back(msg);
        true
    }

    pub(crate) fn drain_batch(&self) -> (Vec<ServerMsg>, bool, bool) {
        let mut inner = self.queue.lock().unwrap();
        let out: Vec<_> = inner.frames.drain(..).collect();
        (out, inner.closed, inner.slow_consumer)
    }

    fn close(&self) {
        let mut inner = self.queue.lock().unwrap();
        inner.closed = true;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.queue.lock().unwrap().closed
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ClientCaps {
    pub(crate) allow_deflate: bool,
    pub(crate) allow_tab_groups: bool,
    pub(crate) allow_syntax_highlights: bool,
    pub(crate) allow_theme: bool,
    pub(crate) allow_term_notifications: bool,
}

struct ClientSlot {
    client_id: ClientId,
    client_name: String,
    peer_label: String,
    permissions: PeerPermissions,
    paired_token_id: Option<String>,
    allow_tab_groups: bool,
    allow_syntax_highlights: bool,
    allow_theme: bool,
    allow_term_notifications: bool,
    suspended: bool,
    subscriptions: HashSet<BufferId>,
    outbox: Arc<ClientOutbox>,
    connected_since: Instant,
}

type PresenceMap = HashMap<BufferId, HashMap<ClientId, (String, CursorState)>>;

/// Shared pub/sub hub mapping connected clients and buffer subscriptions.
pub struct MultiplexerHub {
    next_client_id: AtomicU64,
    clients: Mutex<HashMap<ClientId, ClientSlot>>,
    presence: Mutex<PresenceMap>,
}

impl Default for MultiplexerHub {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiplexerHub {
    pub fn new() -> Self {
        Self {
            // 0 is reserved for HOST_CLIENT_ID.
            next_client_id: AtomicU64::new(1),
            clients: Mutex::new(HashMap::new()),
            presence: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn register_client(
        &self,
        client_name: String,
        peer_label: String,
        permissions: PeerPermissions,
        allow_deflate: bool,
    ) -> Result<(ClientId, Arc<ClientOutbox>), ()> {
        self.register_client_with_token(
            client_name,
            peer_label,
            permissions,
            None,
            ClientCaps {
                allow_deflate,
                ..Default::default()
            },
        )
    }

    pub(crate) fn register_client_with_token(
        &self,
        client_name: String,
        peer_label: String,
        permissions: PeerPermissions,
        paired_token_id: Option<String>,
        caps: ClientCaps,
    ) -> Result<(ClientId, Arc<ClientOutbox>), ()> {
        let mut guard = self.clients.lock().unwrap();
        if guard.len() >= MAX_CLIENTS {
            return Err(());
        }
        let client_id = self.next_client_id.fetch_add(1, Ordering::SeqCst);
        let outbox = Arc::new(ClientOutbox::new());
        guard.insert(
            client_id,
            ClientSlot {
                client_id,
                client_name,
                peer_label,
                permissions,
                paired_token_id,
                allow_tab_groups: caps.allow_tab_groups,
                allow_syntax_highlights: caps.allow_syntax_highlights,
                allow_theme: caps.allow_theme,
                allow_term_notifications: caps.allow_term_notifications,
                suspended: false,
                subscriptions: HashSet::new(),
                outbox: outbox.clone(),
                connected_since: Instant::now(),
            },
        );
        Ok((client_id, outbox))
    }

    fn remove_client(&self, client_id: ClientId) {
        self.clients.lock().unwrap().remove(&client_id);
        let mut affected = Vec::new();
        {
            let mut pres = self.presence.lock().unwrap();
            for (&buf_id, map) in pres.iter_mut() {
                if map.remove(&client_id).is_some() {
                    affected.push(buf_id);
                }
            }
        }
        for buf_id in affected {
            self.broadcast_presence(buf_id);
        }
    }

    pub fn set_subscribed(&self, client_id: ClientId, buf_id: BufferId, subscribed: bool) {
        if let Some(slot) = self.clients.lock().unwrap().get_mut(&client_id) {
            if subscribed {
                slot.subscriptions.insert(buf_id);
            } else {
                slot.subscriptions.remove(&buf_id);
            }
        }
        if !subscribed {
            let removed = self
                .presence
                .lock()
                .unwrap()
                .get_mut(&buf_id)
                .is_some_and(|m| m.remove(&client_id).is_some());
            if removed {
                self.broadcast_presence(buf_id);
            }
        }
    }

    pub fn update_presence(&self, client_id: ClientId, buf_id: BufferId, cursor: CursorState) {
        let label = {
            let clients = self.clients.lock().unwrap();
            let Some(slot) = clients.get(&client_id) else {
                return;
            };
            if !slot.subscriptions.contains(&buf_id) {
                return;
            }
            slot.peer_label.clone()
        };
        self.presence
            .lock()
            .unwrap()
            .entry(buf_id)
            .or_default()
            .insert(client_id, (label, cursor));
        self.broadcast_presence(buf_id);
    }

    fn broadcast_presence(&self, buf_id: BufferId) {
        let peers = self
            .presence
            .lock()
            .unwrap()
            .get(&buf_id)
            .map(|m| {
                m.iter()
                    .map(
                        |(&cid, (label, cursor))| super::protocol::RemotePeerCursor {
                            client_id: cid,
                            label: label.clone(),
                            color_slot: (cid % 8) as u8,
                            cursor: cursor.clone(),
                        },
                    )
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.broadcast_to_subscribers(buf_id, ServerMsg::PresenceUpdate { buf_id, peers });
    }

    /// Broadcast a message to all clients subscribed to `buf_id`.
    pub fn broadcast_to_subscribers(&self, buf_id: BufferId, msg: ServerMsg) {
        self.broadcast_to_subscribers_except(buf_id, None, msg);
    }

    /// Mark `client_id` as suspended (mobile background) or active again.
    /// Returns the client's sorted subscribed `BufferId`s so `Resume` can
    /// re-snapshot every open buffer in deterministic order.
    pub fn set_suspended(&self, client_id: ClientId, suspended: bool) -> Vec<BufferId> {
        let mut clients = self.clients.lock().unwrap();
        let Some(slot) = clients.get_mut(&client_id) else {
            return Vec::new();
        };
        slot.suspended = suspended;
        let mut subs: Vec<BufferId> = slot.subscriptions.iter().copied().collect();
        subs.sort_unstable();
        subs
    }

    /// Broadcast a message to all clients subscribed to `buf_id`, optionally
    /// excluding `exclude_client` (so the originating client receives its own
    /// `ack_client_op: Some(...)` delta without a duplicate unacked copy).
    pub fn broadcast_to_subscribers_except(
        &self,
        buf_id: BufferId,
        exclude_client: Option<ClientId>,
        msg: ServerMsg,
    ) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| {
                !c.suspended
                    && c.subscriptions.contains(&buf_id)
                    && exclude_client != Some(c.client_id)
            })
            .map(|c| c.outbox.clone())
            .collect();
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Whether `client_id` opted into `"syntax_highlights"` during `Hello`.
    pub fn client_allows_syntax_highlights(&self, client_id: ClientId) -> bool {
        self.clients
            .lock()
            .unwrap()
            .get(&client_id)
            .is_some_and(|c| c.allow_syntax_highlights)
    }

    /// Whether any active (non-suspended) client currently subscribed to `buf_id`
    /// opted into `"syntax_highlights"`.
    pub fn has_syntax_highlight_subscribers(&self, buf_id: BufferId) -> bool {
        self.clients
            .lock()
            .unwrap()
            .values()
            .any(|c| !c.suspended && c.allow_syntax_highlights && c.subscriptions.contains(&buf_id))
    }

    /// Broadcast a `ServerMsg::SyntaxHighlights` frame only to clients subscribed
    /// to `buf_id` that advertised `"syntax_highlights"` during `Hello`.
    pub fn broadcast_syntax_highlights(&self, buf_id: BufferId, msg: ServerMsg) {
        self.broadcast_syntax_highlights_except(buf_id, None, msg);
    }

    /// Broadcast a `ServerMsg::SyntaxHighlights` frame only to `"syntax_highlights"`
    /// subscribers of `buf_id`, optionally excluding `exclude_client`.
    pub fn broadcast_syntax_highlights_except(
        &self,
        buf_id: BufferId,
        exclude_client: Option<ClientId>,
        msg: ServerMsg,
    ) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| {
                !c.suspended
                    && c.allow_syntax_highlights
                    && c.subscriptions.contains(&buf_id)
                    && exclude_client != Some(c.client_id)
            })
            .map(|c| c.outbox.clone())
            .collect();
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Whether any active connected client opted into `"term_notifications"` during `Hello`.
    pub fn has_term_notification_subscribers(&self) -> bool {
        self.clients
            .lock()
            .unwrap()
            .values()
            .any(|c| !c.suspended && c.allow_term_notifications)
    }

    /// Broadcast a `ServerMsg::TermNotification` to all active connected clients
    /// that advertised `"term_notifications"` during `Hello` (regardless of
    /// whether they are currently subscribed to that terminal's live grid).
    pub fn broadcast_term_notification(&self, msg: ServerMsg) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| !c.suspended && c.allow_term_notifications)
            .map(|c| c.outbox.clone())
            .collect();
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Whether any connected client opted into `"theme"` during `Hello`.
    pub fn has_theme_subscribers(&self) -> bool {
        self.clients.lock().unwrap().values().any(|c| c.allow_theme)
    }

    /// Broadcast the active host theme palette to all connected clients that
    /// advertised the `"theme"` capability during `Hello`.
    pub fn broadcast_theme(&self, theme: WireThemePalette) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| !c.suspended && c.allow_theme)
            .map(|c| c.outbox.clone())
            .collect();
        if targets.is_empty() {
            return;
        }
        let msg = ServerMsg::ThemePalette {
            theme: Box::new(theme),
        };
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Broadcast updated host workspace tab groups to all connected clients
    /// that advertised the `"tab_groups"` capability during `Hello`.
    pub fn broadcast_tab_groups(&self, tab_groups: Vec<WireTabGroup>) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| !c.suspended && c.allow_tab_groups)
            .map(|c| c.outbox.clone())
            .collect();
        if targets.is_empty() {
            return;
        }
        let msg = ServerMsg::TabGroupsUpdated { tab_groups };
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Broadcast a global session event (`BufferAdded`, `BufferRemoved`,
    /// `HostShuttingDown`) to every connected client.
    pub fn broadcast_all(&self, msg: ServerMsg) {
        if let ServerMsg::BufferRemoved { buf_id } = &msg {
            self.presence.lock().unwrap().remove(buf_id);
        }
        let targets: Vec<Arc<ClientOutbox>> = {
            let mut clients = self.clients.lock().unwrap();
            if let ServerMsg::BufferRemoved { buf_id } = &msg {
                for c in clients.values_mut() {
                    c.subscriptions.remove(buf_id);
                }
            }
            clients.values().map(|c| c.outbox.clone()).collect()
        };
        for outbox in targets {
            let _ = outbox.try_push(msg.clone());
        }
    }

    /// Send a targeted message to one specific connected client.
    pub fn send_to(&self, client_id: ClientId, msg: ServerMsg) -> bool {
        let target = self
            .clients
            .lock()
            .unwrap()
            .get(&client_id)
            .map(|c| c.outbox.clone());
        target.is_some_and(|o| o.try_push(msg))
    }

    /// Close every connected client's outbox cleanly without injecting a
    /// `Forbidden` error (used during graceful host shutdown).
    pub fn close_all_clean(&self) {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.outbox.clone())
            .collect();
        for outbox in targets {
            outbox.close();
        }
    }

    /// Force-disconnect a connected client (e.g. `[K] Kick` in `*multiplexer*`).
    pub fn kick(&self, client_id: ClientId) -> bool {
        if let Some(slot) = self.clients.lock().unwrap().get(&client_id) {
            let _ = slot.outbox.try_push(ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "disconnected by host".into(),
                client_op_id: None,
            });
            slot.outbox.close();
            return true;
        }
        false
    }

    /// Force-disconnect all live WebSocket sessions authenticated with `token_id`.
    pub fn kick_by_token_id(&self, token_id: &str) -> usize {
        let targets: Vec<Arc<ClientOutbox>> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .filter(|c| c.paired_token_id.as_deref() == Some(token_id))
            .map(|c| c.outbox.clone())
            .collect();
        let count = targets.len();
        for outbox in targets {
            let _ = outbox.try_push(ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "paired device token revoked by host".into(),
                client_op_id: None,
            });
            outbox.close();
        }
        count
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    pub fn connected_clients(&self) -> Vec<ConnectedClientInfo> {
        self.clients
            .lock()
            .unwrap()
            .values()
            .map(|c| ConnectedClientInfo {
                client_id: c.client_id,
                client_name: c.client_name.clone(),
                peer_label: c.peer_label.clone(),
                permissions: c.permissions.clone(),
                subscribed_buffers: c.subscriptions.iter().copied().collect(),
                connected_since: c.connected_since,
            })
            .collect()
    }
}

/// Running HTTPS + WebSocket multiplexer server. Dropping stops it cleanly.
pub struct MultiplexerServer {
    transport: Arc<dyn MultiplexerTransport>,
    auth: Arc<Mutex<AuthPolicy>>,
    paired_tokens: Arc<PairedTokenStore>,
    pairing: Arc<PairingStore>,
    hub: Arc<MultiplexerHub>,
    stopping: AtomicBool,
    stop: Arc<AtomicBool>,
    accept_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct InflightGuard(Arc<AtomicUsize>);
impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl MultiplexerServer {
    pub fn start(
        transport: Arc<dyn MultiplexerTransport>,
        auth: AuthPolicy,
        backend: Arc<dyn MultiplexerBackend>,
        hub: Arc<MultiplexerHub>,
    ) -> Self {
        Self::start_with_auth_handle(transport, Arc::new(Mutex::new(auth)), backend, hub)
    }

    /// Start with a pre-created shared `AuthPolicy` handle (avoids startup races
    /// when an async transport like `TailnetTransport` resolves `SelfNode` owner
    /// identity concurrently with server startup).
    pub fn start_with_auth_handle(
        transport: Arc<dyn MultiplexerTransport>,
        auth: Arc<Mutex<AuthPolicy>>,
        backend: Arc<dyn MultiplexerBackend>,
        hub: Arc<MultiplexerHub>,
    ) -> Self {
        Self::start_with_auth_and_tokens(
            transport,
            auth,
            Arc::new(PairedTokenStore::load(None)),
            backend,
            hub,
        )
    }

    /// Start with a shared `AuthPolicy` handle and a persistent [`PairedTokenStore`].
    pub fn start_with_auth_and_tokens(
        transport: Arc<dyn MultiplexerTransport>,
        auth: Arc<Mutex<AuthPolicy>>,
        paired_tokens: Arc<PairedTokenStore>,
        backend: Arc<dyn MultiplexerBackend>,
        hub: Arc<MultiplexerHub>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let pairing = Arc::new(PairingStore::default());
        let inflight = Arc::new(AtomicUsize::new(0));

        let t_bg = transport.clone();
        let a_bg = auth.clone();
        let pt_bg = paired_tokens.clone();
        let p_bg = pairing.clone();
        let b_bg = backend.clone();
        let h_bg = hub.clone();
        let s_bg = stop.clone();

        let accept_handle = std::thread::Builder::new()
            .name("macros-multiplexer-accept".into())
            .spawn(move || {
                while !s_bg.load(Ordering::Relaxed) {
                    match t_bg.accept() {
                        Ok(conn) => {
                            let prev = inflight.fetch_add(1, Ordering::AcqRel);
                            if prev >= MAX_INFLIGHT_CONNS {
                                inflight.fetch_sub(1, Ordering::AcqRel);
                                b_bg.log("rejected connection: max in-flight limit reached".into());
                                drop(conn);
                                continue;
                            }
                            let guard = InflightGuard(inflight.clone());
                            let a = a_bg.clone();
                            let pt = pt_bg.clone();
                            let p = p_bg.clone();
                            let b = b_bg.clone();
                            let h = h_bg.clone();
                            let t = t_bg.clone();
                            let s = s_bg.clone();
                            if std::thread::Builder::new()
                                .name("macros-multiplexer-conn".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    serve_connection(conn.stream, conn.peer, t, a, pt, p, b, h, s);
                                })
                                .is_err()
                            {
                                // `guard` drops automatically and decrements `inflight`.
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) if s_bg.load(Ordering::Relaxed) => break,
                        Err(e) => {
                            b_bg.log(format!("accept error: {e}"));
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .expect("spawn multiplexer accept thread");

        Self {
            transport,
            auth,
            paired_tokens,
            pairing,
            hub,
            stopping: AtomicBool::new(false),
            stop,
            accept_thread: Mutex::new(Some(accept_handle)),
        }
    }

    pub fn status(&self) -> TransportStatus {
        self.transport.status()
    }

    pub fn hub(&self) -> &Arc<MultiplexerHub> {
        &self.hub
    }

    pub fn pairing(&self) -> &Arc<PairingStore> {
        &self.pairing
    }

    pub fn paired_tokens(&self) -> &Arc<PairedTokenStore> {
        &self.paired_tokens
    }

    pub fn authority(&self) -> String {
        self.transport.authority()
    }

    pub fn cert_fingerprint(&self) -> Option<String> {
        self.transport.cert_fingerprint()
    }

    pub fn set_auth_policy(&self, policy: AuthPolicy) {
        *self.auth.lock().unwrap() = policy;
    }

    pub fn auth_handle(&self) -> Arc<Mutex<AuthPolicy>> {
        self.auth.clone()
    }

    /// Generate a new 5-minute single-use pairing code + URI.
    pub fn create_pairing(&self, level: AccessLevel) -> Result<ActivePairing, String> {
        let (granted_token, effective_level) = match &*self.auth.lock().unwrap() {
            AuthPolicy::Token {
                token,
                level: policy_level,
            } => (Some(token.clone()), level.min(*policy_level)),
            AuthPolicy::OwnerOnly { bearer_token, .. } => (bearer_token.clone(), level),
            AuthPolicy::TailnetAllowlist { bearer_token, .. } => (bearer_token.clone(), level),
        };
        let fp = self.transport.cert_fingerprint();
        self.pairing.generate(
            &self.transport.authority(),
            fp.as_deref(),
            granted_token,
            effective_level,
        )
    }

    pub fn stop(&self, reason: &str) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            self.hub.broadcast_all(ServerMsg::HostShuttingDown {
                reason: reason.to_string(),
            });
            // Brief grace period so connection threads flush `HostShuttingDown`
            // before we close outboxes and tear down the transport.
            std::thread::sleep(Duration::from_millis(40));
            self.hub.close_all_clean();
            self.stop.store(true, Ordering::SeqCst);
            self.transport.shutdown();
            if let Some(handle) = self.accept_thread.lock().unwrap().take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for MultiplexerServer {
    fn drop(&mut self) {
        self.stop("server stopped");
    }
}

// ── Minimal HTTP/1.1 + WebSocket upgrade handler ────────────────────────────

struct ParsedHead {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    leftover: Vec<u8>,
}

fn read_http_head(stream: &mut dyn MultiplexerStream) -> io::Result<ParsedHead> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header deadline exceeded",
            ));
        };
        let _ = stream.set_read_timeout(Some(rem));
        if buf.len() as u64 > MAX_HTTP_HEAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "eof before header",
            ));
        }
        let scan_from = buf.len().saturating_sub(3);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
            break scan_from + pos + 4;
        }
    };
    let head_bytes = &buf[..head_end];
    let leftover = buf[head_end..].to_vec();
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 HTTP header"))?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?
        .to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(ParsedHead {
        method,
        target,
        headers,
        leftover,
    })
}

fn read_body(
    stream: &mut dyn MultiplexerStream,
    head: &ParsedHead,
    max_body: usize,
) -> io::Result<Vec<u8>> {
    read_body_with_timeout(stream, head, max_body, Duration::from_secs(15))
}

fn read_body_with_timeout(
    stream: &mut dyn MultiplexerStream,
    head: &ParsedHead,
    max_body: usize,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let content_len: usize = match head.headers.get("content-length") {
        None => 0,
        Some(s) => s
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed Content-Length"))?,
    };
    if content_len > max_body {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let deadline = Instant::now() + timeout;
    let mut body = Vec::with_capacity(content_len.min(64 * 1024));
    let take_left = head.leftover.len().min(content_len);
    body.extend_from_slice(&head.leftover[..take_left]);
    let mut tmp = [0u8; 16384];
    while body.len() < content_len {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP body deadline exceeded",
            ));
        };
        let _ = stream.set_read_timeout(Some(rem));
        let want = (content_len - body.len()).min(tmp.len());
        let n = stream.read(&mut tmp[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated body",
            ));
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Ok(body)
}

/// Decode a percent-encoded UTF-8 query parameter value (leaving `+` literal).
pub(crate) fn percent_decode_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Sanitize a client-supplied filename so it can be safely created as a single
/// path component inside a fresh staging directory on any OS.
pub(crate) fn sanitize_upload_filename(raw: &str) -> String {
    const MAX_LEN: usize = 120;
    let base = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("upload");
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() {
            continue;
        }
        if matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "upload".into();
    }
    if trimmed.len() <= MAX_LEN {
        return trimmed.to_string();
    }
    // Truncate on a UTF-8 char boundary while preserving a short file extension.
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 24
    {
        let budget = MAX_LEN.saturating_sub(ext.len() + 1);
        let cut = truncate_utf8_boundary(stem, budget).trim_end_matches(['.', ' ']);
        if !cut.is_empty() {
            return format!("{cut}.{ext}");
        }
    }
    let cut = truncate_utf8_boundary(trimmed, MAX_LEN).trim_end_matches(['.', ' ']);
    if cut.is_empty() || cut == "." || cut == ".." {
        "upload".into()
    } else {
        cut.to_string()
    }
}

fn truncate_utf8_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Stage uploaded file bytes under `uploads_root/<random_hex>/<sanitized_filename>`
/// with restrictive `0700` directory and `0600` file permissions.
pub fn stage_upload_in_dir(
    uploads_root: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, (ErrorCode, String)> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err((
            ErrorCode::PayloadTooLarge,
            format!("upload exceeds {} byte limit", MAX_UPLOAD_BYTES),
        ));
    }
    std::fs::create_dir_all(uploads_root).map_err(|e| {
        (
            ErrorCode::Internal,
            format!("create uploads dir {}: {e}", uploads_root.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(uploads_root, std::fs::Permissions::from_mode(0o700));
    }
    let nonce = random_hex(16).map_err(|e| (ErrorCode::Internal, e))?;
    let safe_name = sanitize_upload_filename(filename);
    let target = uploads_root.join(&nonce).join(&safe_name);
    write_bytes_atomic_private(&target, bytes).map_err(|e| (ErrorCode::Internal, e))?;
    let sha256: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let final_path = std::fs::canonicalize(&target).unwrap_or(target);
    let path_str = final_path.to_string_lossy().into_owned();
    Ok(UploadResponse {
        markdown_src: Some(path_str.clone()),
        path: path_str,
        size: bytes.len(),
        sha256,
        staged: true,
    })
}

fn write_http_response(
    stream: &mut dyn MultiplexerStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn bearer_from_headers(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
}

fn parse_byte_range(header: Option<&str>, max_len: usize) -> (usize, usize) {
    let default_len = (64 * 1024).min(max_len);
    let Some(h) = header.and_then(|s| s.strip_prefix("bytes=")) else {
        return (0, default_len);
    };
    let Some((s, e)) = h.split_once('-') else {
        return (0, default_len);
    };
    let start: usize = s.trim().parse().unwrap_or(0);
    let len = if e.trim().is_empty() {
        default_len
    } else {
        e.trim()
            .parse::<usize>()
            .map(|end_inclusive| end_inclusive.saturating_add(1).saturating_sub(start))
            .unwrap_or(default_len)
            .min(max_len)
    };
    (start, len)
}

#[allow(clippy::too_many_arguments)]
fn serve_connection(
    mut stream: Box<dyn MultiplexerStream>,
    peer: PeerIdentity,
    transport: Arc<dyn MultiplexerTransport>,
    auth: Arc<Mutex<AuthPolicy>>,
    paired_tokens: Arc<PairedTokenStore>,
    pairing: Arc<PairingStore>,
    backend: Arc<dyn MultiplexerBackend>,
    hub: Arc<MultiplexerHub>,
    stop: Arc<AtomicBool>,
) {
    let Ok(head) = read_http_head(stream.as_mut()) else {
        return;
    };
    let path = head.target.split('?').next().unwrap_or(&head.target);

    // 1. Unauthenticated liveness probe.
    if head.method == "GET" && path == "/v1/health" {
        let body = serde_json::json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "protocol_min": PROTOCOL_MIN_VERSION,
        })
        .to_string();
        let _ = write_http_response(
            stream.as_mut(),
            "200 OK",
            "application/json",
            &[],
            body.as_bytes(),
        );
        return;
    }

    // Reject browser-initiated requests (`Origin` / `Sec-Fetch-Site`) to prevent
    // Cross-Site WebSocket Hijacking (CSWSH) and CSRF against ambient tailnet IP auth.
    // Native `MultiplexerClient` never sends browser origin headers.
    if head.headers.contains_key("origin") || head.headers.contains_key("sec-fetch-site") {
        backend.log(format!(
            "rejected browser-origin request on {path} from {}",
            peer.display_label()
        ));
        let _ = write_http_response(
            stream.as_mut(),
            "403 Forbidden",
            "application/json",
            &[],
            br#"{"error":"cross-origin browser requests are not allowed"}"#,
        );
        return;
    }

    // 2. Single-use pairing code exchange (authenticated by the one-time code itself).
    if head.method == "POST" && path == "/v1/pair/exchange" {
        let Ok(body) = read_body(stream.as_mut(), &head, 4096) else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "application/json",
                &[],
                br#"{"error":"invalid body"}"#,
            );
            return;
        };
        let Ok(req) = serde_json::from_slice::<PairExchangeRequest>(&body) else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "application/json",
                &[],
                br#"{"error":"malformed pair exchange request"}"#,
            );
            return;
        };
        match pairing.redeem(&req.code) {
            Ok(active) => {
                // Mint a persistent per-device bearer token so this paired device
                // survives host restarts and can be individually revoked.
                let issued_token = match paired_tokens.issue(&req.client_name, active.level) {
                    Ok((_, raw)) => Some(raw),
                    Err(e) => {
                        backend.log(format!("failed to issue paired device token: {e}"));
                        active.granted_token
                    }
                };
                backend.log(format!(
                    "pairing redeemed by {} ({})",
                    req.client_name,
                    peer.display_label()
                ));
                backend.on_status_changed();
                let resp = PairExchangeResponse {
                    host_name: backend.host_name(),
                    base_url: format!("https://{}", transport.authority()),
                    cert_fingerprint: transport.cert_fingerprint(),
                    token: issued_token,
                    permissions: PeerPermissions::for_level(active.level),
                };
                let json = serde_json::to_vec(&resp).unwrap_or_default();
                let _ =
                    write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
            }
            Err(reason) => {
                backend.log(format!(
                    "pairing rejected from {}: {reason}",
                    peer.display_label()
                ));
                let body = serde_json::json!({ "error": reason }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "403 Forbidden",
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
            }
        }
        return;
    }

    // 3. All remaining endpoints require transport/token authorization.
    let bearer = bearer_from_headers(&head.headers);
    let (perms, paired_token_id) = match auth.lock().unwrap().authorize(&peer, bearer) {
        Ok(p) => (p, None),
        Err(reason) => {
            if let Some(tok) = bearer
                && let Some((tid, p)) = paired_tokens.verify_and_touch(tok)
            {
                (p, Some(tid))
            } else {
                backend.log(format!(
                    "auth rejected {} on {path}: {reason}",
                    peer.display_label()
                ));
                let body = serde_json::json!({ "error": reason }).to_string();
                let status = if reason.starts_with("unauthorized") {
                    "401 Unauthorized"
                } else {
                    "403 Forbidden"
                };
                let _ = write_http_response(
                    stream.as_mut(),
                    status,
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
                return;
            }
        }
    };

    // 4. WebSocket upgrade on `/v1/multiplexer`.
    if head.method == "GET" && path == "/v1/multiplexer" {
        let Some(ws_key) = head.headers.get("sec-websocket-key") else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "text/plain",
                &[],
                b"missing Sec-WebSocket-Key",
            );
            return;
        };
        let accept = ws::derive_accept_key(ws_key.as_bytes());
        let upgrade = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if stream.write_all(upgrade.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
        let ws = WebSocket::from_raw_socket(
            PrefixedStream {
                prefix: head.leftover,
                pos: 0,
                inner: stream,
            },
            Role::Server,
            Some(WsConfig {
                max_message_size: Some(MAX_EDIT_BYTES + (1 << 20)),
                max_frame_size: Some(MAX_EDIT_BYTES + (1 << 20)),
            }),
        );
        serve_websocket(ws, peer, perms, paired_token_id, backend, hub, stop);
        return;
    }

    // 5. Authenticated REST endpoints.
    if head.method == "GET" && path == "/v1/session" {
        let info = SessionInfo {
            protocol: PROTOCOL_VERSION,
            session_id: backend.session_id(),
            host: backend.host_name(),
            macros_version: env!("CARGO_PKG_VERSION").to_string(),
            cwd: backend.cwd(),
            capabilities: backend.capabilities(),
            buffer_count: backend.list_buffers().len(),
            client_count: hub.client_count(),
            peer_user: peer.tailnet_user.clone(),
            peer_node: peer.tailnet_node.clone(),
            permissions: perms,
        };
        let json = serde_json::to_vec(&info).unwrap_or_default();
        let _ = write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
        return;
    }

    if head.method == "GET" && path == "/v1/buffers" {
        let list = backend.list_buffers();
        let json = serde_json::to_vec(&list).unwrap_or_default();
        let _ = write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
        return;
    }

    if head.method == "GET"
        && let Some(rest) = path.strip_prefix("/v1/buffers/")
        && let Some(id_str) = rest.strip_suffix("/bytes")
        && let Ok(buf_id) = id_str.parse::<u64>()
    {
        // Support either query `?offset=N&len=M` or HTTP `Range: bytes=s-e`.
        let mut offset = None;
        let mut len = None;
        if let Some((_, query)) = head.target.split_once('?') {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "offset" => offset = v.parse::<usize>().ok(),
                        "len" => len = v.parse::<usize>().ok(),
                        _ => {}
                    }
                }
            }
        }
        let (req_off, req_len) = match (offset, len) {
            (Some(o), Some(l)) => (o, l.min(MAX_EDIT_BYTES)),
            (Some(o), None) => (o, (64 * 1024).min(MAX_EDIT_BYTES)),
            _ => parse_byte_range(
                head.headers.get("range").map(String::as_str),
                MAX_EDIT_BYTES,
            ),
        };
        match backend.read_buffer_bytes(buf_id, req_off, req_len) {
            Ok((bytes, total)) => {
                let total_s = total.to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "200 OK",
                    "application/octet-stream",
                    &[("X-Total-Length", &total_s)],
                    &bytes,
                );
            }
            Err((_, msg)) => {
                let body = serde_json::json!({ "error": msg }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "404 Not Found",
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
            }
        }
        return;
    }

    if head.method == "GET"
        && let Some(sha) = path.strip_prefix("/v1/blobs/")
        && sha.len() == 64
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        match backend.read_blob(&sha.to_ascii_lowercase()) {
            Some(bytes) => {
                let _ = write_http_response(
                    stream.as_mut(),
                    "200 OK",
                    "application/octet-stream",
                    &[("Cache-Control", "public, max-age=31536000, immutable")],
                    &bytes,
                );
            }
            None => {
                let _ = write_http_response(
                    stream.as_mut(),
                    "404 Not Found",
                    "application/json",
                    &[],
                    br#"{"error":"blob not found"}"#,
                );
            }
        }
        return;
    }

    if head.method == "POST" && path == "/v1/uploads" {
        if !perms.can_edit {
            let _ = write_http_response(
                stream.as_mut(),
                "403 Forbidden",
                "application/json",
                &[],
                br#"{"error":"read-only access"}"#,
            );
            return;
        }
        if let Some(cl_str) = head.headers.get("content-length") {
            match cl_str.parse::<usize>() {
                Ok(cl) if cl > MAX_UPLOAD_BYTES => {
                    let body = serde_json::json!({
                        "error": format!("upload exceeds {} byte limit", MAX_UPLOAD_BYTES)
                    })
                    .to_string();
                    let _ = write_http_response(
                        stream.as_mut(),
                        "413 Payload Too Large",
                        "application/json",
                        &[],
                        body.as_bytes(),
                    );
                    return;
                }
                Err(_) => {
                    let _ = write_http_response(
                        stream.as_mut(),
                        "400 Bad Request",
                        "application/json",
                        &[],
                        br#"{"error":"malformed Content-Length"}"#,
                    );
                    return;
                }
                Ok(_) => {}
            }
        }
        let body = match read_body_with_timeout(
            stream.as_mut(),
            &head,
            MAX_UPLOAD_BYTES,
            Duration::from_secs(60),
        ) {
            Ok(b) => b,
            Err(e) => {
                let err_body = serde_json::json!({
                    "error": format!("invalid upload body: {e}")
                })
                .to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "400 Bad Request",
                    "application/json",
                    &[],
                    err_body.as_bytes(),
                );
                return;
            }
        };
        let raw_name = head
            .target
            .split_once('?')
            .and_then(|(_, q)| {
                q.split('&').find_map(|pair| {
                    pair.split_once('=')
                        .filter(|(k, _)| *k == "filename")
                        .map(|(_, v)| percent_decode_utf8(v))
                })
            })
            .or_else(|| head.headers.get("x-filename").cloned())
            .unwrap_or_else(|| "upload".into());
        let buf_id_param: Option<BufferId> = head
            .target
            .split_once('?')
            .and_then(|(_, q)| {
                q.split('&').find_map(|pair| {
                    pair.split_once('=')
                        .filter(|(k, _)| *k == "buf_id")
                        .and_then(|(_, v)| v.parse::<BufferId>().ok())
                })
            })
            .or_else(|| {
                head.headers
                    .get("x-buffer-id")
                    .and_then(|v| v.parse::<BufferId>().ok())
            });

        let result = match buf_id_param {
            Some(buf_id) => backend.upload_buffer_image(buf_id, &raw_name, &body),
            None => backend.stage_upload(&raw_name, &body),
        };
        match result {
            Ok(resp) => {
                backend.log(format!(
                    "staged upload ({} bytes) from {} -> {}",
                    resp.size,
                    peer.display_label(),
                    resp.path
                ));
                let json = serde_json::to_vec(&resp).unwrap_or_default();
                let _ =
                    write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
            }
            Err((code, msg)) => {
                let status = match code {
                    ErrorCode::PayloadTooLarge => "413 Payload Too Large",
                    ErrorCode::Forbidden => "403 Forbidden",
                    ErrorCode::BufferNotFound => "404 Not Found",
                    ErrorCode::InvalidRequest | ErrorCode::ReadOnlyOrNarrowed => "400 Bad Request",
                    _ => "500 Internal Server Error",
                };
                let err_body = serde_json::json!({ "error": msg }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    status,
                    "application/json",
                    &[],
                    err_body.as_bytes(),
                );
            }
        }
        return;
    }

    let _ = write_http_response(
        stream.as_mut(),
        "404 Not Found",
        "application/json",
        &[],
        br#"{"error":"not found"}"#,
    );
}

/// Replays any leftover bytes already read past `\r\n\r\n` into our WebSocket reader.
struct PrefixedStream {
    prefix: Vec<u8>,
    pos: usize,
    inner: Box<dyn MultiplexerStream>,
}

impl Read for PrefixedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let n = (self.prefix.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.prefix[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

impl Write for PrefixedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn serve_websocket(
    mut ws: WebSocket<PrefixedStream>,
    peer: PeerIdentity,
    perms: PeerPermissions,
    paired_token_id: Option<String>,
    backend: Arc<dyn MultiplexerBackend>,
    hub: Arc<MultiplexerHub>,
    stop: Arc<AtomicBool>,
) {
    // Expect `Hello` within 10s.
    let _ = ws
        .get_ref()
        .inner
        .set_read_timeout(Some(Duration::from_secs(10)));
    let (client_name, caps) = match ws.read() {
        Ok(Message::Text(txt)) => match serde_json::from_str::<ClientMsg>(&txt) {
            Ok(ClientMsg::Hello {
                protocol_min,
                protocol_max,
                client_name,
                capabilities,
            }) => {
                if protocol_max < PROTOCOL_MIN_VERSION || protocol_min > PROTOCOL_VERSION {
                    let err = ServerMsg::Error {
                        code: ErrorCode::ProtocolMismatch,
                        message: format!(
                            "host speaks v{PROTOCOL_MIN_VERSION}..=v{PROTOCOL_VERSION}, client asked v{protocol_min}..=v{protocol_max}"
                        ),
                        client_op_id: None,
                    };
                    if let Ok(m) = encode_server_ws_message(&err, false) {
                        let _ = ws.send(m);
                    }
                    let _ = ws.close();
                    return;
                }
                let caps = ClientCaps {
                    allow_deflate: capabilities.iter().any(|c| c == "deflate"),
                    allow_tab_groups: capabilities.iter().any(|c| c == "tab_groups"),
                    allow_syntax_highlights: capabilities.iter().any(|c| c == "syntax_highlights"),
                    allow_theme: capabilities.iter().any(|c| c == "theme"),
                    allow_term_notifications: capabilities
                        .iter()
                        .any(|c| c == "term_notifications"),
                };
                (client_name, caps)
            }
            _ => {
                let _ = ws.close();
                return;
            }
        },
        _ => return,
    };

    let allow_deflate = caps.allow_deflate;
    let allow_theme = caps.allow_theme;
    let Ok((client_id, outbox)) = hub.register_client_with_token(
        client_name.clone(),
        peer.display_label(),
        perms.clone(),
        paired_token_id,
        caps,
    ) else {
        let err = ServerMsg::Error {
            code: ErrorCode::Forbidden,
            message: "max client limit reached".into(),
            client_op_id: None,
        };
        if let Ok(m) = encode_server_ws_message(&err, false) {
            let _ = ws.send(m);
        }
        let _ = ws.close();
        return;
    };

    backend.log(format!(
        "client #{client_id} connected: {client_name} ({})",
        peer.display_label()
    ));
    backend.on_status_changed();

    let welcome = ServerMsg::Welcome {
        protocol: PROTOCOL_VERSION,
        capabilities: backend.capabilities(),
        session_id: backend.session_id(),
        host: backend.host_name(),
        cwd: backend.cwd(),
        client_id,
        policy: perms.clone(),
    };
    let _ = outbox.try_push(welcome);
    if allow_theme && let Some(theme) = backend.theme_palette() {
        let _ = outbox.try_push(ServerMsg::ThemePalette {
            theme: Box::new(theme),
        });
    }

    // Short read timeout lets one connection thread smoothly interleave inbound
    // reads and outbound `ClientOutbox` flushes without splitting the TLS stream.
    let _ = ws
        .get_ref()
        .inner
        .set_read_timeout(Some(Duration::from_millis(20)));
    let _ = ws
        .get_ref()
        .inner
        .set_write_timeout(Some(Duration::from_secs(10)));

    let mut last_ping = Instant::now();
    loop {
        // 1. Drain outbound queue first.
        let (batch, closed, slow) = outbox.drain_batch();
        for msg in batch {
            match encode_server_ws_message(&msg, allow_deflate) {
                Ok(frame) => {
                    if ws.send(frame).is_err() {
                        hub.remove_client(client_id);
                        backend.on_client_disconnected(client_id);
                        backend.on_status_changed();
                        return;
                    }
                }
                Err(e) => {
                    backend.log(format!(
                        "encode ServerMsg failed for client #{client_id}: {e}"
                    ));
                }
            }
        }
        if slow {
            let err = ServerMsg::Error {
                code: ErrorCode::SlowConsumer,
                message: "outbound queue overflowed; please reconnect and resync".into(),
                client_op_id: None,
            };
            if let Ok(m) = encode_server_ws_message(&err, false) {
                let _ = ws.send(m);
            }
            let _ = ws.close();
            break;
        }
        if closed || stop.load(Ordering::Relaxed) {
            let _ = ws.close();
            break;
        }
        if last_ping.elapsed() >= Duration::from_secs(20) {
            if ws.send(Message::Ping(Vec::new())).is_err() {
                break;
            }
            last_ping = Instant::now();
        }

        // 2. Poll inbound frame.
        match ws.read() {
            Ok(Message::Text(txt)) => {
                if txt.len() > MAX_EDIT_BYTES + (64 << 10) {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "message exceeds 16 MiB limit".into(),
                        client_op_id: None,
                    });
                    continue;
                }
                match serde_json::from_str::<ClientMsg>(&txt) {
                    Ok(msg) => dispatch_client_msg(client_id, &perms, msg, &backend, &hub, &outbox),
                    Err(e) => {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: format!("invalid json: {e}"),
                            client_op_id: None,
                        });
                    }
                }
            }
            Ok(Message::Binary(bin)) => match decode_binary_frame(&bin) {
                Ok((BIN_TAG_TERM_INPUT, buf_id, payload)) => {
                    if !perms.can_edit {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "read-only client cannot send terminal input".into(),
                            client_op_id: None,
                        });
                    } else {
                        backend.handle_term_input(client_id, &perms, buf_id, payload);
                    }
                }
                Ok((tag, _, _)) => {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("unsupported binary frame tag 0x{tag:02x}"),
                        client_op_id: None,
                    });
                }
                Err(e) => {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: e,
                        client_op_id: None,
                    });
                }
            },
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // Normal poll tick — loop back to drain outbox.
            }
            Err(_) => break,
        }
    }

    hub.remove_client(client_id);
    backend.on_client_disconnected(client_id);
    backend.on_status_changed();
    backend.log(format!("client #{client_id} disconnected"));
}

fn subscribe_one(
    client_id: ClientId,
    buf_id: BufferId,
    last_seen_rev: Option<u64>,
    viewport: Option<ViewportHint>,
    backend: &Arc<dyn MultiplexerBackend>,
    hub: &Arc<MultiplexerHub>,
    outbox: &Arc<ClientOutbox>,
) {
    // Subscribe before snapshotting so concurrent broadcasts are never missed.
    hub.set_subscribed(client_id, buf_id, true);
    match backend.subscribe(client_id, buf_id, last_seen_rev, viewport.clone()) {
        Ok(mut replies) => {
            // Fall back to a single full snapshot if catchup deltas would crowd the outbox.
            if last_seen_rev.is_some()
                && replies.len() > CLIENT_QUEUE_CAP / 2
                && let Ok(full) = backend.subscribe(client_id, buf_id, None, viewport)
            {
                replies = full;
            }
            for r in replies {
                let _ = outbox.try_push(r);
            }
        }
        Err((code, message)) => {
            hub.set_subscribed(client_id, buf_id, false);
            let _ = outbox.try_push(ServerMsg::Error {
                code,
                message,
                client_op_id: None,
            });
        }
    }
}

fn dispatch_client_msg(
    client_id: ClientId,
    perms: &PeerPermissions,
    msg: ClientMsg,
    backend: &Arc<dyn MultiplexerBackend>,
    hub: &Arc<MultiplexerHub>,
    outbox: &Arc<ClientOutbox>,
) {
    match msg {
        ClientMsg::Ping { seq } => {
            let _ = outbox.try_push(ServerMsg::Pong { seq });
        }
        ClientMsg::ListBuffers => {
            let (buffers, tab_groups) = backend.list_buffers_and_tab_groups();
            let _ = outbox.try_push(ServerMsg::BufferList {
                buffers,
                tab_groups,
            });
        }
        ClientMsg::Subscribe {
            buf_id,
            last_seen_rev,
            viewport,
        } => {
            subscribe_one(
                client_id,
                buf_id,
                last_seen_rev,
                viewport,
                backend,
                hub,
                outbox,
            );
        }
        ClientMsg::BatchSubscribe { buffers } => {
            for item in buffers.into_iter().take(64) {
                subscribe_one(
                    client_id,
                    item.buf_id,
                    item.last_seen_rev,
                    item.viewport,
                    backend,
                    hub,
                    outbox,
                );
            }
        }
        ClientMsg::Unsubscribe { buf_id } => {
            hub.set_subscribed(client_id, buf_id, false);
            backend.on_client_unsubscribed(client_id, buf_id);
        }
        ClientMsg::Suspend => {
            hub.set_suspended(client_id, true);
            backend.on_client_suspended(client_id);
        }
        ClientMsg::Resume => {
            let subs = hub.set_suspended(client_id, false);
            for buf_id in subs {
                match backend.subscribe(client_id, buf_id, None, None) {
                    Ok(replies) => {
                        for r in replies {
                            let _ = outbox.try_push(r);
                        }
                    }
                    Err((ErrorCode::BufferNotFound | ErrorCode::Forbidden, _)) => {
                        hub.set_subscribed(client_id, buf_id, false);
                    }
                    Err((code, message)) => {
                        let _ = outbox.try_push(ServerMsg::Error {
                            code,
                            message,
                            client_op_id: None,
                        });
                    }
                }
            }
        }
        ClientMsg::Presence { buf_id, cursor } => {
            hub.update_presence(client_id, buf_id, cursor);
        }
        other => {
            // Enforce edit/command permissions uniformly before reaching backend.
            let denied = match &other {
                ClientMsg::TextEdit { .. }
                | ClientMsg::TextUndo { .. }
                | ClientMsg::GridOp { .. }
                | ClientMsg::HexEdit { .. }
                | ClientMsg::TermResize { .. }
                | ClientMsg::TermPaste { .. }
                | ClientMsg::TermMouse { .. }
                | ClientMsg::TermFocus { .. }
                | ClientMsg::SpawnTerminal { .. }
                | ClientMsg::BufferScroll { .. }
                | ClientMsg::SplitPane { .. }
                | ClientMsg::ClosePane { .. }
                | ClientMsg::NewTabGroup { .. }
                | ClientMsg::CloseTabGroup { .. }
                | ClientMsg::PromptResponse { .. }
                | ClientMsg::TransientInvoke { .. }
                | ClientMsg::TransientDismiss { .. }
                | ClientMsg::KillBuffer { .. }
                | ClientMsg::RenameBuffer { .. } => !perms.can_edit,
                ClientMsg::LspRequest {
                    kind: super::protocol::RemoteLspKind::Rename { .. },
                    ..
                } => !perms.can_edit,
                ClientMsg::SpecialAction {
                    action: SpecialInput::Command { .. },
                    ..
                } => !perms.can_eval_commands,
                ClientMsg::SpecialAction {
                    action: SpecialInput::Key { .. },
                    ..
                } => !perms.can_edit,
                ClientMsg::SaveBuffer { .. } | ClientMsg::SaveBufferAs { .. } => !perms.can_save,
                ClientMsg::OpenFile { .. }
                | ClientMsg::OpenMagit { .. }
                | ClientMsg::SearchProject { .. }
                | ClientMsg::CompletePath { .. }
                | ClientMsg::ListDirectory { .. } => !perms.can_open_files,
                ClientMsg::EvalCommand { .. } => !perms.can_eval_commands,
                _ => false,
            };
            if denied {
                let op_id = match &other {
                    ClientMsg::TextEdit { client_op_id, .. }
                    | ClientMsg::GridOp { client_op_id, .. }
                    | ClientMsg::HexEdit { client_op_id, .. } => Some(*client_op_id),
                    _ => None,
                };
                let _ = outbox.try_push(ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "permission denied for this access level".into(),
                    client_op_id: op_id,
                });
                return;
            }
            // Enforce payload & batch caps on text edits.
            if let ClientMsg::TextEdit {
                edits,
                client_op_id,
                ..
            } = &other
            {
                if edits.len() > MAX_EDITS_PER_BATCH {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: format!("edit batch exceeds {MAX_EDITS_PER_BATCH} edits"),
                        client_op_id: Some(*client_op_id),
                    });
                    return;
                }
                let total: usize = edits.iter().map(|e| e.text.len()).sum();
                if total > MAX_EDIT_BYTES {
                    let _ = outbox.try_push(ServerMsg::Error {
                        code: ErrorCode::PayloadTooLarge,
                        message: "edit exceeds 16 MiB cap".into(),
                        client_op_id: Some(*client_op_id),
                    });
                    return;
                }
            }
            for r in backend.handle_client_msg(client_id, perms, other) {
                let _ = outbox.try_push(r);
            }
        }
    }
}

/// Helper to generate a new random session ID for a multiplexer host.
pub fn new_session_id() -> String {
    random_hex(12).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, TcpStream};

    use rustls::StreamOwned;
    use rustls::pki_types::ServerName;

    use super::*;
    use crate::multiplexer::BufferKind;
    use crate::multiplexer::ot::{RevisionLog, apply_edits_to_string};
    use crate::multiplexer::protocol::{ByteEdit, DecorationState, TextMeta};
    use crate::multiplexer::transport::local_https::{LocalHttpsTransport, client_tls_config};

    struct MockBackend {
        hub: Arc<MultiplexerHub>,
        doc: Mutex<(String, RevisionLog)>,
        blobs: HashMap<String, Vec<u8>>,
        term_inputs: Mutex<Vec<(BufferId, Vec<u8>)>>,
        term_pastes: Mutex<Vec<(BufferId, String)>>,
        uploads_dir: Option<std::path::PathBuf>,
    }

    impl MultiplexerBackend for MockBackend {
        fn session_id(&self) -> String {
            "sess-1".into()
        }
        fn host_name(&self) -> String {
            "test-host".into()
        }
        fn cwd(&self) -> String {
            "/work".into()
        }
        fn list_buffers(&self) -> Vec<BufferSummary> {
            let (text, log) = &*self.doc.lock().unwrap();
            vec![BufferSummary {
                buf_id: 1,
                name: "main.rs".into(),
                kind: BufferKind::Text,
                path: Some("/work/main.rs".into()),
                major_mode: "rust".into(),
                modified: false,
                read_only: false,
                rev: log.current_rev(),
                special_mode: None,
                size_hint: text.len(),
                command_running: false,
                has_unread: false,
            }]
        }
        fn subscribe(
            &self,
            _client_id: ClientId,
            buf_id: BufferId,
            last_seen_rev: Option<u64>,
            _viewport: Option<ViewportHint>,
        ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
            if buf_id != 1 {
                return Err((ErrorCode::BufferNotFound, "no such buffer".into()));
            }
            let (text, log) = &*self.doc.lock().unwrap();
            if let Some(since) = last_seen_rev
                && let Some(deltas) = log.deltas_since(since)
            {
                return Ok(deltas
                    .into_iter()
                    .map(|d| ServerMsg::TextDelta {
                        buf_id: 1,
                        rev: d.rev,
                        origin_client: d.origin_client,
                        ack_client_op: None,
                        edits: d.edits.clone(),
                    })
                    .collect());
            }
            Ok(vec![ServerMsg::TextSnapshot {
                buf_id: 1,
                rev: log.current_rev(),
                text: text.clone(),
                meta: Box::new(TextMeta {
                    name: "main.rs".into(),
                    major_mode: "rust".into(),
                    ..Default::default()
                }),
                decorations: Box::new(DecorationState::default()),
            }])
        }
        fn read_buffer_bytes(
            &self,
            buf_id: BufferId,
            offset: usize,
            len: usize,
        ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
            if buf_id != 1 {
                return Err((ErrorCode::BufferNotFound, "no such buffer".into()));
            }
            let (text, _) = &*self.doc.lock().unwrap();
            let b = text.as_bytes();
            let s = offset.min(b.len());
            let e = (s + len).min(b.len());
            Ok((b[s..e].to_vec(), b.len()))
        }
        fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
            self.blobs.get(sha256).cloned()
        }
        fn stage_upload(
            &self,
            filename: &str,
            bytes: &[u8],
        ) -> Result<UploadResponse, (ErrorCode, String)> {
            if let Some(dir) = &self.uploads_dir {
                stage_upload_in_dir(dir, filename, bytes)
            } else {
                Err((ErrorCode::Internal, "no upload dir configured".into()))
            }
        }
        fn handle_client_msg(
            &self,
            client_id: ClientId,
            _perms: &PeerPermissions,
            msg: ClientMsg,
        ) -> Vec<ServerMsg> {
            match msg {
                ClientMsg::TermPaste { buf_id, text } => {
                    self.term_pastes.lock().unwrap().push((buf_id, text));
                }
                ClientMsg::TextEdit {
                    buf_id: 1,
                    base_rev,
                    client_op_id,
                    edits,
                } => {
                    let mut guard = self.doc.lock().unwrap();
                    let Some(rebased) = guard.1.rebase_edits(base_rev, &edits, client_id) else {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::ResyncRequired,
                            message: "stale base_rev".into(),
                            client_op_id: Some(client_op_id),
                        }];
                    };
                    let (applied, inv) = apply_edits_to_string(&mut guard.0, &rebased);
                    let rev = guard.1.push(client_id, applied.clone(), inv);
                    drop(guard);
                    self.hub.broadcast_to_subscribers(
                        1,
                        ServerMsg::TextDelta {
                            buf_id: 1,
                            rev,
                            origin_client: client_id,
                            ack_client_op: Some(client_op_id),
                            edits: applied,
                        },
                    );
                }
                _ => {}
            }
            Vec::new()
        }
        fn handle_term_input(
            &self,
            _client_id: ClientId,
            _perms: &PeerPermissions,
            buf_id: BufferId,
            bytes: &[u8],
        ) {
            self.term_inputs
                .lock()
                .unwrap()
                .push((buf_id, bytes.to_vec()));
        }
        fn on_client_disconnected(&self, _client_id: ClientId) {}
        fn log(&self, _line: String) {}
    }

    fn tls_request(addr: std::net::SocketAddr, fp: &str, raw_req: &str) -> String {
        let cfg = client_tls_config(Some(fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let mut s = StreamOwned::new(conn, sock);
        s.write_all(raw_req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        resp
    }

    #[test]
    fn loopback_https_pairing_rest_and_ws_multiplexing_end_to_end() {
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let hub = Arc::new(MultiplexerHub::new());
        let blob_sha = "a".repeat(64);
        let mut blobs = HashMap::new();
        blobs.insert(blob_sha.clone(), b"PNGDATA".to_vec());
        let backend = Arc::new(MockBackend {
            hub: hub.clone(),
            doc: Mutex::new(("hello world".into(), RevisionLog::new(0))),
            blobs,
            term_inputs: Mutex::new(Vec::new()),
            term_pastes: Mutex::new(Vec::new()),
            uploads_dir: None,
        });
        let server = MultiplexerServer::start(
            transport,
            AuthPolicy::Token {
                token: "tok-secret".into(),
                level: AccessLevel::Owner,
            },
            backend.clone(),
            hub.clone(),
        );

        // 1. /v1/health succeeds without auth.
        let health = tls_request(
            addr,
            &fp,
            "GET /v1/health HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");

        // 2. /v1/buffers rejects unauthenticated requests.
        let unauth = tls_request(
            addr,
            &fp,
            "GET /v1/buffers HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

        // 3. Pairing code exchange works once and rejects replay.
        let pairing = server.create_pairing(AccessLevel::Owner).unwrap();
        let pair_body = serde_json::json!({
            "code": pairing.code,
            "client_name": "laptop",
        })
        .to_string();
        let pair_req = format!(
            "POST /v1/pair/exchange HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            pair_body.len(),
            pair_body
        );
        let pair_resp = tls_request(addr, &fp, &pair_req);
        assert!(pair_resp.starts_with("HTTP/1.1 200 OK"), "{pair_resp}");
        let pair_json = pair_resp.split("\r\n\r\n").nth(1).unwrap();
        let exchanged: PairExchangeResponse = serde_json::from_str(pair_json).unwrap();
        let issued_tok = exchanged.token.expect("issued per-device token");
        assert!(!issued_tok.is_empty());
        assert_eq!(server.paired_tokens().list().len(), 1);
        // Replaying the same single-use code is refused!
        let pair_replay = tls_request(addr, &fp, &pair_req);
        assert!(pair_replay.starts_with("HTTP/1.1 403"), "{pair_replay}");

        // 4. Blob fetch & ranged buffer byte fetch work with the issued per-device token.
        let blob_resp = tls_request(
            addr,
            &fp,
            &format!(
                "GET /v1/blobs/{blob_sha} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {issued_tok}\r\n\r\n"
            ),
        );
        assert!(blob_resp.ends_with("PNGDATA"), "{blob_resp}");

        let range_resp = tls_request(
            addr,
            &fp,
            &format!(
                "GET /v1/buffers/1/bytes?offset=6&len=5 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {issued_tok}\r\n\r\n"
            ),
        );
        assert!(range_resp.ends_with("world"), "{range_resp}");

        // 5. Connect over TLS WebSocket to /v1/multiplexer, subscribe, edit, send binary PTY input.
        let cfg = client_tls_config(Some(&fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let mut ws = ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", "Bearer tok-secret")],
            tls,
            None,
        )
        .unwrap();

        let hello = serde_json::to_string(&ClientMsg::Hello {
            protocol_min: 1,
            protocol_max: 1,
            client_name: "client-a".into(),
            capabilities: vec!["deflate".into()],
        })
        .unwrap();
        ws.send(Message::Text(hello)).unwrap();

        let msg1 = ws.read().unwrap();
        let welcome: ServerMsg = serde_json::from_str(msg1.to_text().unwrap()).unwrap();
        assert!(matches!(welcome, ServerMsg::Welcome { client_id: 1, .. }));

        // Subscribe to buffer 1.
        let sub = serde_json::to_string(&ClientMsg::Subscribe {
            buf_id: 1,
            last_seen_rev: None,
            viewport: None,
        })
        .unwrap();
        ws.send(Message::Text(sub)).unwrap();
        let snap: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            snap,
            ServerMsg::TextSnapshot { buf_id: 1, rev: 0, ref text, .. } if text == "hello world"
        ));

        // Send a TextEdit and receive the acked TextDelta.
        let edit = serde_json::to_string(&ClientMsg::TextEdit {
            buf_id: 1,
            base_rev: 0,
            client_op_id: 7,
            edits: vec![ByteEdit::new(11, 11, "!")],
        })
        .unwrap();
        ws.send(Message::Text(edit)).unwrap();
        let delta: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            delta,
            ServerMsg::TextDelta {
                buf_id: 1,
                rev: 1,
                ack_client_op: Some(7),
                ..
            }
        ));
        assert_eq!(backend.doc.lock().unwrap().0, "hello world!");

        // Send raw binary PTY input frame.
        let bin = super::super::protocol::encode_binary_frame(BIN_TAG_TERM_INPUT, 9, b"ls\r");
        ws.send(Message::Binary(bin)).unwrap();
        let ping = serde_json::to_string(&ClientMsg::Ping { seq: 42 }).unwrap();
        ws.send(Message::Text(ping)).unwrap();
        let pong: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(pong, ServerMsg::Pong { seq: 42 });
        assert_eq!(
            backend.term_inputs.lock().unwrap().as_slice(),
            &[(9, b"ls\r".to_vec())]
        );

        let _ = ws.close();
        server.stop("test done");
    }

    #[test]
    fn upload_filename_sanitization_and_percent_decoding() {
        assert_eq!(sanitize_upload_filename("photo.png"), "photo.png");
        assert_eq!(
            sanitize_upload_filename("Screenshot 2026-12-25.png"),
            "Screenshot 2026-12-25.png"
        );
        assert_eq!(sanitize_upload_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_upload_filename(r"C:\Users\me\report.pdf"),
            "report.pdf"
        );
        assert_eq!(sanitize_upload_filename(""), "upload");
        assert_eq!(sanitize_upload_filename("."), "upload");
        assert_eq!(sanitize_upload_filename(".."), "upload");
        assert_eq!(sanitize_upload_filename("///"), "upload");
        assert_eq!(sanitize_upload_filename("a\0b\nc:d?.txt"), "abc_d_.txt");

        let long_name = format!("{}.png", "a".repeat(200));
        let sanitized = sanitize_upload_filename(&long_name);
        assert!(sanitized.len() <= 120);
        assert!(sanitized.ends_with(".png"), "{sanitized}");

        assert_eq!(
            percent_decode_utf8("Screenshot%202026%20a+b%20r%C3%A9sum%C3%A9.png"),
            "Screenshot 2026 a+b résumé.png"
        );
    }

    #[test]
    fn upload_endpoint_stages_files_and_enforces_permissions_and_limits() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-mux-upload-test-{}-{}",
            std::process::id(),
            random_hex(6).unwrap()
        ));
        let uploads_dir = tmp.join("uploads");
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let base_url = format!("https://127.0.0.1:{}", addr.port());

        let hub = Arc::new(MultiplexerHub::new());
        let backend = Arc::new(MockBackend {
            hub: hub.clone(),
            doc: Mutex::new(("hello".into(), RevisionLog::new(0))),
            blobs: HashMap::new(),
            term_inputs: Mutex::new(Vec::new()),
            term_pastes: Mutex::new(Vec::new()),
            uploads_dir: Some(uploads_dir.clone()),
        });
        let tokens = Arc::new(PairedTokenStore::load(None));
        let (_, ro_token) = tokens.issue("ro-viewer", AccessLevel::ReadOnly).unwrap();
        let server = MultiplexerServer::start_with_auth_and_tokens(
            transport,
            Arc::new(Mutex::new(AuthPolicy::Token {
                token: "rw-secret".into(),
                level: AccessLevel::Owner,
            })),
            tokens,
            backend.clone(),
            hub,
        );

        // 1. Authenticated owner upload succeeds, verifies SHA-256, and preserves filename.
        let payload = b"\x89PNG\r\n\x1a\nfake-image-bytes";
        let uploaded = crate::multiplexer::client::upload_file(
            &base_url,
            Some("rw-secret"),
            Some(&fp),
            "Screenshot 2026-12-25.png",
            payload,
        )
        .expect("upload should succeed");
        assert_eq!(uploaded.size, payload.len());
        let staged_path = std::path::PathBuf::from(&uploaded.path);
        assert!(staged_path.exists());
        assert_eq!(std::fs::read(&staged_path).unwrap(), payload);
        assert_eq!(
            staged_path.file_name().and_then(|n| n.to_str()),
            Some("Screenshot 2026-12-25.png")
        );
        let canon_root = std::fs::canonicalize(&uploads_dir).unwrap();
        assert!(staged_path.starts_with(&canon_root));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&staged_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 2. Path traversal filename is confined inside the staging directory.
        let trav = crate::multiplexer::client::upload_file(
            &base_url,
            Some("rw-secret"),
            Some(&fp),
            "../../escape.txt",
            b"safe",
        )
        .expect("sanitized upload should succeed");
        let trav_path = std::path::PathBuf::from(&trav.path);
        assert!(trav_path.starts_with(&canon_root));
        assert_eq!(
            trav_path.file_name().and_then(|n| n.to_str()),
            Some("escape.txt")
        );

        // 3. Read-only peer is denied (403 Forbidden).
        let ro_err = crate::multiplexer::client::upload_file(
            &base_url,
            Some(&ro_token),
            Some(&fp),
            "nope.txt",
            b"blocked",
        )
        .unwrap_err();
        assert!(ro_err.contains("403"), "{ro_err}");

        // 4. Unauthenticated upload is denied (401 Unauthorized).
        let unauth_resp = tls_request(
            addr,
            &fp,
            "POST /v1/uploads?filename=a.txt HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\nhi",
        );
        assert!(unauth_resp.starts_with("HTTP/1.1 401"), "{unauth_resp}");

        // 5. Browser Origin header is rejected (CSRF protection).
        let origin_resp = tls_request(
            addr,
            &fp,
            "POST /v1/uploads?filename=a.txt HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer rw-secret\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\n\r\nhi",
        );
        assert!(origin_resp.starts_with("HTTP/1.1 403"), "{origin_resp}");

        // 6. Oversized Content-Length gets 413 Payload Too Large.
        let huge_len = MAX_UPLOAD_BYTES + 1;
        let huge_resp = tls_request(
            addr,
            &fp,
            &format!(
                "POST /v1/uploads?filename=big.bin HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer rw-secret\r\nContent-Length: {huge_len}\r\n\r\n"
            ),
        );
        assert!(huge_resp.starts_with("HTTP/1.1 413"), "{huge_resp}");

        // 7. TermPaste enforces can_edit (denied for read-only, delivered for owner).
        let cfg = client_tls_config(Some(&fp)).unwrap();
        let connect_ws = |tok: &str| {
            let sock = TcpStream::connect(addr).unwrap();
            let conn = rustls::ClientConnection::new(
                cfg.clone(),
                ServerName::try_from("localhost").unwrap(),
            )
            .unwrap();
            let tls = StreamOwned::new(conn, sock);
            let mut ws = ws::client_with_config(
                &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
                &[("Authorization", &format!("Bearer {tok}"))],
                tls,
                None,
            )
            .unwrap();
            let hello = serde_json::to_string(&ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "c".into(),
                capabilities: vec![],
            })
            .unwrap();
            ws.send(Message::Text(hello)).unwrap();
            let _ = ws.read().unwrap(); // Welcome
            ws
        };

        let mut ro_ws = connect_ws(&ro_token);
        ro_ws
            .send(Message::Text(
                serde_json::to_string(&ClientMsg::TermPaste {
                    buf_id: 9,
                    text: "/tmp/file.png".into(),
                })
                .unwrap(),
            ))
            .unwrap();
        let ro_reply: ServerMsg =
            serde_json::from_str(ro_ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            ro_reply,
            ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        ));
        let _ = ro_ws.close();

        let mut rw_ws = connect_ws("rw-secret");
        rw_ws
            .send(Message::Text(
                serde_json::to_string(&ClientMsg::TermPaste {
                    buf_id: 9,
                    text: uploaded.path.clone(),
                })
                .unwrap(),
            ))
            .unwrap();
        rw_ws
            .send(Message::Text(
                serde_json::to_string(&ClientMsg::Ping { seq: 1 }).unwrap(),
            ))
            .unwrap();
        let pong: ServerMsg =
            serde_json::from_str(rw_ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(pong, ServerMsg::Pong { seq: 1 });
        assert_eq!(
            backend.term_pastes.lock().unwrap().as_slice(),
            &[(9, uploaded.path)]
        );

        let _ = rw_ws.close();
        server.stop("test done");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn outbox_coalesces_theme_and_preserves_highlight_order_after_text_delta() {
        let outbox = ClientOutbox::new();
        let make_theme = |name: &str| ServerMsg::ThemePalette {
            theme: Box::new(WireThemePalette {
                name: Some(name.into()),
                is_dark: true,
                background: "#18181a".into(),
                foreground: "#d8dee9".into(),
                faces: HashMap::new(),
            }),
        };

        assert!(outbox.try_push(make_theme("macros-dark")));
        assert!(outbox.try_push(make_theme("macros-light")));

        // Push SyntaxHighlights(rev=1), then TextDelta(rev=2), then SyntaxHighlights(rev=2).
        // Coalescing must move SyntaxHighlights(rev=2) to the tail AFTER TextDelta(rev=2).
        assert!(outbox.try_push(ServerMsg::SyntaxHighlights {
            buf_id: 1,
            rev: 1,
            range_start: 0,
            range_end: 10,
            spans: vec![],
            language: Some("rust".into()),
        }));
        assert!(outbox.try_push(ServerMsg::TextDelta {
            buf_id: 1,
            rev: 2,
            origin_client: 0,
            ack_client_op: None,
            edits: vec![],
        }));
        assert!(outbox.try_push(ServerMsg::SyntaxHighlights {
            buf_id: 1,
            rev: 2,
            range_start: 0,
            range_end: 15,
            spans: vec![],
            language: Some("rust".into()),
        }));

        let (batch, _, _) = outbox.drain_batch();
        assert_eq!(batch.len(), 3);
        assert!(matches!(
            &batch[0],
            ServerMsg::ThemePalette { theme } if theme.name.as_deref() == Some("macros-light")
        ));
        assert!(matches!(&batch[1], ServerMsg::TextDelta { rev: 2, .. }));
        assert!(matches!(
            &batch[2],
            ServerMsg::SyntaxHighlights {
                rev: 2,
                range_end: 15,
                ..
            }
        ));
    }

    #[test]
    fn hub_gates_syntax_highlights_and_theme_by_client_capabilities() {
        let hub = MultiplexerHub::new();
        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        let (ios_id, ios_outbox) = hub
            .register_client_with_token(
                "ios".into(),
                "ios".into(),
                owner.clone(),
                None,
                ClientCaps {
                    allow_syntax_highlights: true,
                    allow_theme: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (desktop_id, desktop_outbox) = hub
            .register_client_with_token(
                "desktop".into(),
                "desktop".into(),
                owner,
                None,
                ClientCaps {
                    allow_tab_groups: true,
                    ..Default::default()
                },
            )
            .unwrap();

        hub.set_subscribed(ios_id, 42, true);
        hub.set_subscribed(desktop_id, 42, true);

        assert!(hub.client_allows_syntax_highlights(ios_id));
        assert!(!hub.client_allows_syntax_highlights(desktop_id));
        assert!(hub.has_syntax_highlight_subscribers(42));
        assert!(!hub.has_syntax_highlight_subscribers(99));
        assert!(hub.has_theme_subscribers());

        hub.broadcast_syntax_highlights(
            42,
            ServerMsg::SyntaxHighlights {
                buf_id: 42,
                rev: 1,
                range_start: 0,
                range_end: 10,
                spans: vec![],
                language: Some("rust".into()),
            },
        );
        hub.broadcast_theme(WireThemePalette {
            name: Some("macros-dark".into()),
            is_dark: true,
            background: "#18181a".into(),
            foreground: "#d8dee9".into(),
            faces: HashMap::new(),
        });

        let (ios_msgs, _, _) = ios_outbox.drain_batch();
        let (desktop_msgs, _, _) = desktop_outbox.drain_batch();
        assert_eq!(ios_msgs.len(), 2);
        assert!(matches!(ios_msgs[0], ServerMsg::SyntaxHighlights { .. }));
        assert!(matches!(ios_msgs[1], ServerMsg::ThemePalette { .. }));
        assert!(
            desktop_msgs.is_empty(),
            "desktop client must not receive highlight/theme frames without opting in"
        );
    }

    #[test]
    fn hub_suspend_pauses_broadcasts_and_gates_term_notifications() {
        let hub = MultiplexerHub::new();
        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        let (ios_id, ios_outbox) = hub
            .register_client_with_token(
                "ios-duo".into(),
                "ios-duo".into(),
                owner.clone(),
                None,
                ClientCaps {
                    allow_syntax_highlights: true,
                    allow_theme: true,
                    allow_term_notifications: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (desktop_id, desktop_outbox) = hub
            .register_client_with_token(
                "desktop".into(),
                "desktop".into(),
                owner,
                None,
                ClientCaps::default(),
            )
            .unwrap();

        hub.set_subscribed(ios_id, 10, true);
        hub.set_subscribed(ios_id, 2, true);
        hub.set_subscribed(desktop_id, 10, true);

        // Active iOS receives TermNotification; desktop does not.
        assert!(hub.has_term_notification_subscribers());
        hub.broadcast_term_notification(ServerMsg::TermNotification {
            buf_id: 99,
            title: "*build*".into(),
            body: "cargo test — ✓".into(),
            exit_code: Some(0),
            bell: false,
            command_running: false,
            kind: Some(crate::multiplexer::protocol::WireTermNotificationKind::CommandFinished),
            notif_id: None,
            duration_ms: Some(15_000),
            urgency: None,
        });
        assert_eq!(ios_outbox.drain_batch().0.len(), 1);
        assert!(desktop_outbox.drain_batch().0.is_empty());

        // Suspending iOS suppresses broadcasts to iOS while desktop still receives them.
        let subs_on_suspend = hub.set_suspended(ios_id, true);
        assert_eq!(subs_on_suspend, vec![2, 10]);
        assert!(!hub.has_term_notification_subscribers());
        assert!(!hub.has_syntax_highlight_subscribers(10));

        hub.broadcast_to_subscribers(
            10,
            ServerMsg::TextDelta {
                buf_id: 10,
                rev: 1,
                origin_client: 0,
                ack_client_op: None,
                edits: vec![],
            },
        );
        hub.broadcast_term_notification(ServerMsg::TermNotification {
            buf_id: 99,
            title: "*build*".into(),
            body: "bg".into(),
            exit_code: None,
            bell: true,
            command_running: false,
            kind: Some(crate::multiplexer::protocol::WireTermNotificationKind::Bell),
            notif_id: None,
            duration_ms: None,
            urgency: None,
        });
        assert!(ios_outbox.drain_batch().0.is_empty());
        assert_eq!(desktop_outbox.drain_batch().0.len(), 1);

        // Resuming returns sorted subscriptions and re-enables broadcasts.
        let subs_on_resume = hub.set_suspended(ios_id, false);
        assert_eq!(subs_on_resume, vec![2, 10]);
        assert!(hub.has_term_notification_subscribers());
        assert!(hub.has_syntax_highlight_subscribers(10));
    }
}
