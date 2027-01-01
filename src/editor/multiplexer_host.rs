//! Host-side editor integration for the HTTPS Buffer Multiplexer (`src/multiplexer/`).
//!
//! Mirrors `src/editor/mcp.rs`: background `MultiplexerServer` connection threads never
//! touch [`Editor`] directly. Every editor read/write crosses an unbounded
//! channel (`MultiplexerHostRequest`) and executes on GPUI's foreground task, while
//! [`MultiplexerHostState`] broadcasts live edits, decorations, terminal frames, grid
//! recalculations, and hex mutations out to subscribed clients via [`MultiplexerHub`].
//!
//! Key invariant (Phase 2): remote edits to a buffer target `Document::id`
//! directly in **either** `self.active` OR `self.inactive`, so a remote client
//! editing `bar.rs` never disturbs the host user's active buffer, cursor, or
//! pane focus.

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
use crate::multiplexer::config::TransportMode;
use crate::multiplexer::ot::RevisionLog;
use crate::multiplexer::protocol::{
    BufferSummary, ByteEdit, ClientMsg, DecorationState, ErrorCode, GridAppliedDelta, GridMeta,
    GridMutation, GridSheetMeta, GridViewportData, HexMutation, PromptKind, RemoteLspKind,
    RemoteLspResult, SearchHit, ServerMsg, SpecialInput, TextMeta, UploadResponse, ViewportHint,
    WireCellStyle, WireCommandInfo, WireDiagnostic, WireGridCell, WireLineImage, WirePaneLayout,
    WireTabGroup, WireTermDelta, WireTermImagePlacement, WireTermNotificationKind,
    WireTermPromptMark, WireTermRow, WireTermSearchMatch, WireTermSnapshot, WireThemePalette,
    WireTransientColumn, WireTransientRow, parse_transient_switch,
};
use crate::multiplexer::server::{
    ActivePairing, ConnectedClientInfo, MultiplexerBackend, MultiplexerHub, MultiplexerServer,
};
use crate::multiplexer::term_wire::{
    TerminalResizeTracker, build_wire_term_snapshot, diff_term_rows, snapshot_rows_and_marks,
    wire_link_from_term_target, wire_mouse_to_rustty,
};
use crate::multiplexer::transport::{AuthPolicy, MultiplexerTransport, TransportStatus};
use crate::multiplexer::{
    AUTO_HIGHLIGHT_MAX_BYTES, AccessLevel, BufferId, BufferKind, ClientId,
    DEFAULT_EXCLUDE_PATTERNS, HOST_CLIENT_ID, MAX_REQUEST_HIGHLIGHT_BYTES, PeerPermissions,
    TerminalResizePolicy, build_syntax_highlights_from_parts, is_excluded_buffer,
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

/// Structured payload for an actionable multiplexer `ServerMsg::TermNotification`.
pub(super) struct TermNotificationPayload {
    pub title: String,
    pub body: String,
    pub exit_code: Option<i32>,
    pub bell: bool,
    pub command_running: bool,
    pub kind: WireTermNotificationKind,
    pub notif_id: Option<String>,
    pub duration_ms: Option<u64>,
    pub urgency: Option<u8>,
}

/// Work a background `MultiplexerServer` thread asks the GPUI foreground [`Editor`] to do.
pub(crate) enum MultiplexerHostRequest {
    ListBuffers(Sender<Vec<BufferSummary>>),
    ListTabGroups(Sender<Vec<WireTabGroup>>),
    ListBuffersAndTabGroups(Sender<(Vec<BufferSummary>, Vec<WireTabGroup>)>),
    GetThemePalette(Sender<WireThemePalette>),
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
    UploadBufferImage {
        buf_id: BufferId,
        filename: String,
        bytes: Vec<u8>,
        reply: Sender<Result<UploadResponse, (ErrorCode, String)>>,
    },
    ClientMsg {
        client_id: ClientId,
        perms: PeerPermissions,
        msg: ClientMsg,
        reply: Sender<Vec<ServerMsg>>,
    },
    TermInput {
        client_id: ClientId,
        buf_id: BufferId,
        bytes: Vec<u8>,
    },
    ClientUnsubscribed {
        client_id: ClientId,
        buf_id: BufferId,
    },
    ClientSuspended(ClientId),
    ClientDisconnected(ClientId),
    OwnerResolved {
        user_id: Option<u64>,
        login: Option<String>,
        is_tagged: bool,
    },
    StatusChanged,
    Log(String),
}

/// Per-buffer revision, terminal diff, and resize tracking kept on the host.
#[derive(Default)]
struct BufferSyncState {
    rev_log: RevisionLog,
    last_term_rows: Option<Vec<WireTermRow>>,
    last_term_prompt_marks: Vec<(usize, WireTermPromptMark)>,
    last_term_images: Vec<WireTermImagePlacement>,
    last_term_push: Option<Instant>,
    term_flush_pending: bool,
    /// Per-client & host terminal resize handoff state (`Active`/`Smallest`/`Host`).
    term_resize: TerminalResizeTracker,
    /// Last broadcast Writer (`prose-mode`) image map (`src -> sha256`), used
    /// to broadcast `DecorationsDelta` only when the image set actually changes.
    last_prose_images: HashMap<String, String>,
}

/// Pending remote prompt awaiting `ClientMsg::PromptResponse`.
enum PendingRemotePrompt {
    Minibuffer {
        client_id: ClientId,
        buf_id: BufferId,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        kind: PromptKind,
        callback: String,
    },
    HelmChoice {
        client_id: ClientId,
        buf_id: BufferId,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        candidate_callbacks: HashMap<String, String>,
        default_callback: String,
        execute_command: bool,
    },
}

impl PendingRemotePrompt {
    fn client_id(&self) -> ClientId {
        match self {
            Self::Minibuffer { client_id, .. } | Self::HelmChoice { client_id, .. } => *client_id,
        }
    }
}

/// Active remote transient menu awaiting `ClientMsg::TransientInvoke` / `TransientDismiss`.
struct PendingRemoteTransient {
    client_id: ClientId,
    buf_id: BufferId,
    sticky: bool,
    /// Allowlist of command names offered in this transient's rows, preventing
    /// non-owner clients from invoking arbitrary commands via `TransientInvoke`.
    allowed_commands: HashSet<String>,
}

/// Shared host-side state accessed by both foreground editor hooks and blob reads.
pub(crate) struct HostSyncStore {
    session_id: String,
    pub(super) host_name: String,
    cwd: String,
    /// Resolved Tailscale owner identity preserved across live auth policy toggles.
    pub(super) owner_user_id: Option<u64>,
    pub(super) owner_login: Option<String>,
    pub(super) host_is_tagged: bool,
    pub(super) exclude_patterns: Vec<String>,
    /// Buffers explicitly shared by the user via `multiplexer-share-buffer`, overriding
    /// sensitive-buffer exclusion patterns.
    explicit_shared: HashSet<BufferId>,
    /// Buffers explicitly hidden via `multiplexer-unshare-buffer`.
    explicit_private: HashSet<BufferId>,
    /// Content-addressed blob cache (`sha256 -> bytes`) for inline images.
    blobs: HashMap<String, Vec<u8>>,
    /// Optional override for the upload staging directory (used in tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) uploads_dir_override: Option<PathBuf>,
    /// Per-buffer revision logs & terminal diff caches.
    buffers: HashMap<BufferId, BufferSyncState>,
    /// Resize policy for multiplexed terminals.
    pub(super) resize_policy: TerminalResizePolicy,
    /// Pending remote prompts (`prompt_id -> PendingRemotePrompt`).
    pending_prompts: HashMap<u64, PendingRemotePrompt>,
    next_prompt_id: u64,
    /// Active remote transient menus (`transient_id -> PendingRemoteTransient`).
    pending_transients: HashMap<u64, PendingRemoteTransient>,
    next_transient_id: u64,
    /// Allowed buffer IDs already announced to connected clients via `BufferList`
    /// or `BufferAdded`, so `TabGroupsUpdated` never references an unannounced buffer.
    announced_buffers: HashSet<BufferId>,
    /// Last workspace tab-group snapshot broadcast via `TabGroupsUpdated`
    /// (used to avoid redundant broadcasts on non-layout updates).
    last_broadcast_tab_groups: Option<Vec<WireTabGroup>>,
    /// Last active theme palette broadcast via `ThemePalette`
    /// (used to avoid redundant broadcasts on no-op theme mutations).
    last_broadcast_theme: Option<WireThemePalette>,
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
            session_id: crate::multiplexer::server::new_session_id(),
            host_name,
            cwd,
            owner_user_id: None,
            owner_login: None,
            host_is_tagged: false,
            exclude_patterns,
            explicit_shared: HashSet::new(),
            explicit_private: HashSet::new(),
            blobs: HashMap::new(),
            uploads_dir_override: None,
            buffers: HashMap::new(),
            resize_policy,
            pending_prompts: HashMap::new(),
            next_prompt_id: 1,
            pending_transients: HashMap::new(),
            next_transient_id: 1,
            announced_buffers: HashSet::new(),
            last_broadcast_tab_groups: None,
            last_broadcast_theme: None,
            suppress_host_broadcast: false,
        }
    }

    fn is_buffer_allowed(&self, doc: &Document) -> bool {
        // Never re-export remote proxy buffers to other clients (prevents loops).
        if doc.remote.is_some() {
            return false;
        }
        if self.explicit_private.contains(&doc.id) {
            return false;
        }
        if doc
            .locals
            .get("multiplexer-private")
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
pub(crate) struct MultiplexerHostState {
    pub(crate) server: MultiplexerServer,
    pub(crate) hub: Arc<MultiplexerHub>,
    pub(crate) sync: Arc<Mutex<HostSyncStore>>,
    pub(crate) transport_mode: TransportMode,
    /// Active pairing QR PNG path (cleaned up on revoke/stop).
    pub(crate) active_qr_path: Option<PathBuf>,
    _drain: Task<()>,
}

impl MultiplexerHostState {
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

impl Drop for MultiplexerHostState {
    fn drop(&mut self) {
        if let Some(p) = self.active_qr_path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct EditorMultiplexerBackend {
    sync: Arc<Mutex<HostSyncStore>>,
    tx: futures::channel::mpsc::UnboundedSender<MultiplexerHostRequest>,
}

impl EditorMultiplexerBackend {
    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> MultiplexerHostRequest) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.tx.unbounded_send(make(tx)).ok()?;
        rx.recv_timeout(HOST_ASK_TIMEOUT).ok()
    }
}

impl MultiplexerBackend for EditorMultiplexerBackend {
    fn session_id(&self) -> String {
        self.sync.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.sync.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.sync.lock().unwrap().cwd.clone()
    }

    fn capabilities(&self) -> Vec<String> {
        let mut caps = vec![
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
            "theme".into(),
            "term_notifications".into(),
            "redo".into(),
            "commands".into(),
            "directory".into(),
            "suspend_resume".into(),
            "batch_subscribe".into(),
            "deflate".into(),
        ];
        caps.dedup();
        caps
    }

    fn theme_palette(&self) -> Option<WireThemePalette> {
        self.ask(MultiplexerHostRequest::GetThemePalette)
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        self.ask(MultiplexerHostRequest::ListBuffers)
            .unwrap_or_default()
    }

    fn list_tab_groups(&self) -> Vec<WireTabGroup> {
        self.ask(MultiplexerHostRequest::ListTabGroups)
            .unwrap_or_default()
    }

    fn list_buffers_and_tab_groups(&self) -> (Vec<BufferSummary>, Vec<WireTabGroup>) {
        self.ask(MultiplexerHostRequest::ListBuffersAndTabGroups)
            .unwrap_or_default()
    }

    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        self.ask(|reply| MultiplexerHostRequest::Subscribe {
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
        self.ask(|reply| MultiplexerHostRequest::ReadBufferBytes {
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

    fn upload_buffer_image(
        &self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        self.ask(|reply| MultiplexerHostRequest::UploadBufferImage {
            buf_id,
            filename: filename.to_string(),
            bytes: bytes.to_vec(),
            reply,
        })
        .unwrap_or_else(|| Err((ErrorCode::Internal, "editor did not respond".into())))
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        // Offload filesystem search & path completion directly onto the server
        // worker thread so large directory walks never freeze GPUI's UI thread!
        match msg {
            ClientMsg::CompletePath { req_id, prefix } => {
                let exclude = self.sync.lock().unwrap().exclude_patterns.clone();
                let entries = file_completions(&prefix)
                    .into_iter()
                    .filter(|entry| {
                        let p = Path::new(entry);
                        let base = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| entry.clone());
                        if is_excluded_buffer(&base, Some(entry), &exclude) {
                            return false;
                        }
                        if let Ok(canon) = std::fs::canonicalize(p) {
                            let cstr = canon.to_string_lossy();
                            let cbase = canon
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| cstr.to_string());
                            if is_excluded_buffer(&cbase, Some(&cstr), &exclude) {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();
                vec![ServerMsg::PathCompletions { req_id, entries }]
            }
            ClientMsg::ListDirectory { req_id, path } => {
                let (cwd, exclude) = {
                    let sync = self.sync.lock().unwrap();
                    (sync.cwd.clone(), sync.exclude_patterns.clone())
                };
                let dir_path = path
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(cwd));
                match crate::multiplexer::list_directory_entries(&dir_path, &exclude) {
                    Ok((resolved_path, entries)) => vec![ServerMsg::DirectoryListing {
                        req_id,
                        path: resolved_path,
                        entries,
                    }],
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::SearchProject {
                req_id,
                query,
                root,
            } => {
                let (cwd, exclude) = {
                    let sync = self.sync.lock().unwrap();
                    (sync.cwd.clone(), sync.exclude_patterns.clone())
                };
                let dir = root.unwrap_or(cwd);
                let matches = search_project_files(&dir, &query, 100, &exclude);
                vec![ServerMsg::SearchResults { req_id, matches }]
            }
            other => self
                .ask(|reply| MultiplexerHostRequest::ClientMsg {
                    client_id,
                    perms: perms.clone(),
                    msg: other,
                    reply,
                })
                .unwrap_or_else(|| {
                    vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: "editor did not respond".into(),
                        client_op_id: None,
                    }]
                }),
        }
    }

    fn handle_term_input(
        &self,
        client_id: ClientId,
        _perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        let _ = self.tx.unbounded_send(MultiplexerHostRequest::TermInput {
            client_id,
            buf_id,
            bytes: bytes.to_vec(),
        });
    }

    fn on_client_unsubscribed(&self, client_id: ClientId, buf_id: BufferId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientUnsubscribed { client_id, buf_id });
    }

    fn on_client_suspended(&self, client_id: ClientId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientSuspended(client_id));
    }

    fn on_client_disconnected(&self, client_id: ClientId) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::ClientDisconnected(client_id));
    }

    fn on_status_changed(&self) {
        let _ = self
            .tx
            .unbounded_send(MultiplexerHostRequest::StatusChanged);
    }

    fn log(&self, line: String) {
        let _ = self.tx.unbounded_send(MultiplexerHostRequest::Log(line));
    }
}

/// Foreground drain loop forwarding [`MultiplexerHostRequest`]s onto [`Editor`].
async fn drain_multiplexer_host(
    mut rx: futures::channel::mpsc::UnboundedReceiver<MultiplexerHostRequest>,
    editor: WeakEntity<Editor>,
    cx: &mut AsyncApp,
) {
    while let Some(req) = rx.next().await {
        let ok = editor
            .update(cx, |ed, cx| ed.handle_multiplexer_host_request(req, cx))
            .is_ok();
        if !ok {
            break;
        }
    }
}

impl Editor {
    /// Start hosting this Macros session on `transport` with `auth_policy`.
    #[cfg(test)]
    pub(crate) fn start_multiplexer_host(
        &mut self,
        transport: Arc<dyn MultiplexerTransport>,
        auth_policy: AuthPolicy,
        host_name: String,
        cx: &mut Context<Self>,
    ) {
        let mode = if transport.cert_fingerprint().is_some() {
            TransportMode::LocalHttps
        } else {
            TransportMode::Tailnet
        };
        let (tx, rx) = futures::channel::mpsc::unbounded();
        self.start_multiplexer_host_full(
            transport,
            Arc::new(Mutex::new(auth_policy)),
            mode,
            host_name,
            (tx, rx),
            cx,
        );
    }

    /// Start hosting with a pre-created shared `AuthPolicy` handle and request
    /// channel (used by tests and callers with an ephemeral in-memory token store).
    #[allow(dead_code)]
    pub(crate) fn start_multiplexer_host_full(
        &mut self,
        transport: Arc<dyn MultiplexerTransport>,
        auth_handle: Arc<Mutex<AuthPolicy>>,
        transport_mode: TransportMode,
        host_name: String,
        channel: (
            futures::channel::mpsc::UnboundedSender<MultiplexerHostRequest>,
            futures::channel::mpsc::UnboundedReceiver<MultiplexerHostRequest>,
        ),
        cx: &mut Context<Self>,
    ) {
        self.start_multiplexer_host_with_tokens(
            transport,
            auth_handle,
            Arc::new(crate::multiplexer::tokens::PairedTokenStore::load(None)),
            transport_mode,
            host_name,
            channel,
            cx,
        );
    }

    /// Start hosting with a persistent [`crate::multiplexer::tokens::PairedTokenStore`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_multiplexer_host_with_tokens(
        &mut self,
        transport: Arc<dyn MultiplexerTransport>,
        auth_handle: Arc<Mutex<AuthPolicy>>,
        paired_tokens: Arc<crate::multiplexer::tokens::PairedTokenStore>,
        transport_mode: TransportMode,
        host_name: String,
        (tx, rx): (
            futures::channel::mpsc::UnboundedSender<MultiplexerHostRequest>,
            futures::channel::mpsc::UnboundedReceiver<MultiplexerHostRequest>,
        ),
        cx: &mut Context<Self>,
    ) {
        self.stop_multiplexer_host("restarting", cx);
        let settings = cx.global::<crate::settings::Settings>();
        let resize_policy =
            TerminalResizePolicy::parse(settings.multiplexer_terminal_resize_policy());
        let extra_excludes = settings.multiplexer_exclude_patterns().to_string();

        let mut sync_store = HostSyncStore::new(
            host_name,
            self.process_cwd.clone(),
            &extra_excludes,
            resize_policy,
        );
        for doc in std::iter::once(&self.active).chain(self.inactive.iter()) {
            if sync_store.is_buffer_allowed(doc) {
                sync_store.announced_buffers.insert(doc.id);
                if self.panes.iter().any(|p| p.buffer == doc.name)
                    && let Some(term) = self.terminals.values().find(|t| t.buffer_name == doc.name)
                {
                    sync_store.buf_state(doc.id).term_resize.seed_host_size(
                        term.size().columns.min(u16::MAX as usize) as u16,
                        term.size().screen_lines.min(u16::MAX as usize) as u16,
                    );
                }
            }
        }
        let sync = Arc::new(Mutex::new(sync_store));
        let hub = Arc::new(MultiplexerHub::new());
        let backend: Arc<dyn MultiplexerBackend> = Arc::new(EditorMultiplexerBackend {
            sync: sync.clone(),
            tx,
        });
        let server = MultiplexerServer::start_with_auth_and_tokens(
            transport,
            auth_handle,
            paired_tokens,
            backend,
            hub.clone(),
        );
        let drain = cx.spawn(async move |weak, cx| {
            drain_multiplexer_host(rx, weak, cx).await;
        });

        self.multiplexer_host = Some(MultiplexerHostState {
            server,
            hub,
            sync,
            transport_mode,
            active_qr_path: None,
            _drain: drain,
        });
        self.multiplexer_ui_changed(cx);
    }

    /// Stop the running multiplexer host server, notifying connected clients cleanly.
    pub(crate) fn stop_multiplexer_host(&mut self, reason: &str, cx: &mut Context<Self>) {
        if let Some(host) = self.multiplexer_host.take() {
            host.server.stop(reason);
            self.multiplexer_ui_changed(cx);
        }
    }

    /// Explicitly share (`share = true`) or hide (`share = false`) a buffer by ID.
    /// Returns `false` if the multiplexer host is not currently running.
    pub(crate) fn multiplexer_host_set_buffer_shared(
        &mut self,
        buf_id: BufferId,
        share: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(host) = &self.multiplexer_host else {
            return false;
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
            if let Some(summary) = self.multiplexer_summary_for_id(buf_id) {
                host.sync.lock().unwrap().announced_buffers.insert(buf_id);
                hub.broadcast_all(ServerMsg::BufferAdded { summary });
            }
        } else {
            host.sync.lock().unwrap().announced_buffers.remove(&buf_id);
            hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
        }
        self.multiplexer_host_on_tab_groups_changed();
        self.multiplexer_ui_changed(cx);
        true
    }

    /// Generate a fresh 5-min pairing code + crisp inline PNG QR file in cache.
    pub(crate) fn multiplexer_host_create_pairing(
        &mut self,
        level: AccessLevel,
        cx: &mut Context<Self>,
    ) -> Result<(ActivePairing, PathBuf), String> {
        let host = self
            .multiplexer_host
            .as_mut()
            .ok_or_else(|| "multiplexer host is not running".to_string())?;
        let pairing = host.server.create_pairing(level)?;
        let qr_path = crate::multiplexer::multiplexer_cache_dir()
            .join(format!("pair-qr-{}.png", pairing.code));
        crate::multiplexer::qr::write_qr_png(&pairing.uri, &qr_path)?;
        if let Some(old) = host.active_qr_path.replace(qr_path.clone())
            && old != qr_path
        {
            let _ = std::fs::remove_file(old);
        }
        self.publish_multiplexer_ui_snapshot();
        self.refresh_multiplexer_dashboard(cx);
        cx.notify();
        Ok((pairing, qr_path))
    }

    /// Revoke the active pairing code and remove its temporary QR PNG.
    pub(crate) fn multiplexer_host_revoke_pairing(&mut self, cx: &mut Context<Self>) {
        if let Some(host) = self.multiplexer_host.as_mut() {
            host.server.pairing().revoke();
            if let Some(p) = host.active_qr_path.take() {
                let _ = std::fs::remove_file(p);
            }
            self.publish_multiplexer_ui_snapshot();
            self.refresh_multiplexer_dashboard(cx);
            cx.notify();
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

    fn multiplexer_summary_of(&self, doc: &Document, rev: u64) -> BufferSummary {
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
        let command_running = if kind == BufferKind::Terminal {
            self.terminals
                .values()
                .find(|t| t.buffer_name == doc.name)
                .is_some_and(|t| t.is_running_activity())
        } else {
            false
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
            command_running,
            has_unread: doc.has_unread_completion,
        }
    }

    fn multiplexer_summary_for_id(&self, buf_id: BufferId) -> Option<BufferSummary> {
        let host = self.multiplexer_host.as_ref()?;
        let doc = self.doc_by_id(buf_id)?;
        let sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return None;
        }
        Some(self.multiplexer_summary_of(doc, sync.current_rev(buf_id)))
    }

    // ── Host -> Client live broadcast hooks (called by Editor mutations) ────

    /// Record and broadcast a host-originated text edit (no-op when multiplexer is off
    /// or when applying an inbound remote edit).
    pub(super) fn multiplexer_host_on_text_edit(
        &self,
        buf_id: BufferId,
        start: usize,
        old_end: usize,
        removed: &str,
        inserted: &str,
    ) {
        let Some(host) = &self.multiplexer_host else {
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
        let prose_dec = if doc.prose.is_some()
            || super::multiplexer_client::is_prose_major_mode(doc.modes.major())
        {
            let dec = self.build_decorations(doc, &mut sync);
            let st = sync.buf_state(buf_id);
            if dec.prose_images != st.last_prose_images {
                st.last_prose_images = dec.prose_images.clone();
                Some(dec)
            } else {
                None
            }
        } else {
            None
        };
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
        if let Some(dec) = prose_dec {
            host.hub.broadcast_to_subscribers(
                buf_id,
                ServerMsg::DecorationsDelta {
                    buf_id,
                    rev,
                    decorations: Box::new(dec),
                },
            );
        }
    }

    /// Broadcast a full text + decorations replacement (e.g., `render_buffer_quiet`,
    /// `revert_buffer`) to subscribed clients.
    pub(super) fn multiplexer_host_on_doc_replaced(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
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
                .push_full_replace(HOST_CLIENT_ID);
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
        self.multiplexer_host_broadcast_highlights(buf_id);
    }

    /// Broadcast fresh tree-sitter syntax highlight spans for `buf_id` only to
    /// subscribed clients that advertised `"syntax_highlights"` during `Hello`.
    /// Fast-paths immediately with zero tree-sitter work when none are subscribed.
    pub(super) fn multiplexer_host_broadcast_highlights(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        if !host.hub.has_syntax_highlight_subscribers(buf_id) {
            return;
        }
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let rev = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            sync.current_rev(buf_id)
        };
        let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
        let msg = build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end);
        host.hub.broadcast_syntax_highlights(buf_id, msg);
    }

    /// Broadcast ONLY `ServerMsg::BufferUpdated { summary }` for `buf_name` so
    /// connected clients see updated `command_running` / `has_unread` badges
    /// without firing a user-facing `ServerMsg::TermNotification`.
    pub(super) fn multiplexer_host_sync_buffer_summary(&self, buf_name: &str) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_name(buf_name) else {
            return;
        };
        let summary = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let rev = sync.current_rev(doc.id);
            self.multiplexer_summary_of(doc, rev)
        };
        host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
    }

    /// Broadcast an actionable terminal notification (explicit `OSC 9`/`777`/`99`,
    /// long-running command completion, or explicit AI agent completion/bell) to
    /// `"term_notifications"`-capable clients, and update `BufferSummary` badges
    /// (`command_running`, `has_unread`) for all connected clients.
    pub(super) fn multiplexer_host_on_term_notification(
        &self,
        buf_name: &str,
        payload: TermNotificationPayload,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_name(buf_name) else {
            return;
        };
        let (buf_id, summary) = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let rev = sync.current_rev(doc.id);
            (doc.id, self.multiplexer_summary_of(doc, rev))
        };
        host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        if host.hub.has_term_notification_subscribers() {
            host.hub
                .broadcast_term_notification(ServerMsg::TermNotification {
                    buf_id,
                    title: payload.title,
                    body: payload.body,
                    exit_code: payload.exit_code,
                    bell: payload.bell,
                    command_running: payload.command_running,
                    kind: Some(payload.kind),
                    notif_id: payload.notif_id,
                    duration_ms: payload.duration_ms,
                    urgency: payload.urgency,
                });
        }
    }

    /// Broadcast the updated host theme palette to all connected clients that
    /// advertised `"theme"` during `Hello`. Fast-paths immediately when none
    /// are connected.
    pub(super) fn multiplexer_host_on_theme_changed(&self, cx: &gpui::App) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        if !host.hub.has_theme_subscribers() {
            return;
        }
        let palette = cx.global::<crate::theme::Theme>().to_wire_palette();
        {
            let mut sync = host.sync.lock().unwrap();
            if sync.last_broadcast_theme.as_ref() == Some(&palette) {
                return;
            }
            sync.last_broadcast_theme = Some(palette.clone());
        }
        host.hub.broadcast_theme(palette);
    }

    /// Broadcast updated decorations/overlays for `buf_id`.
    #[allow(dead_code)]
    pub(super) fn multiplexer_host_on_decorations_changed(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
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
    /// Schedules a one-shot trailing flush if throttled so burst tails (e.g.
    /// shell prompts) are never dropped!
    pub(super) fn multiplexer_host_on_terminal_wakeup(
        &mut self,
        term_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(term) = self.terminals.get(&term_id) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&term.buffer_name) else {
            return;
        };
        let buf_id = doc.id;
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();
        let mut sync = sync_arc.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let now = Instant::now();
        let state = sync.buf_state(buf_id);
        if let Some(last) = state.last_term_push
            && now.duration_since(last) < TERM_THROTTLE
            && !term.exited
        {
            if !state.term_flush_pending {
                state.term_flush_pending = true;
                let wait = TERM_THROTTLE.saturating_sub(now.duration_since(last));
                drop(sync);
                cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = weak.update(cx, |ed, cx| {
                        if let Some(h) = &ed.multiplexer_host {
                            h.sync.lock().unwrap().buf_state(buf_id).term_flush_pending = false;
                        }
                        ed.multiplexer_host_on_terminal_wakeup(term_id, cx);
                    });
                })
                .detach();
            }
            return;
        }
        state.term_flush_pending = false;
        let mut new_blobs: HashMap<String, Vec<u8>> = HashMap::new();
        let wire_snap = snapshot_terminal(term, &mut new_blobs);
        let dirty_rows = diff_term_rows(state.last_term_rows.as_deref(), &wire_snap.lines);
        let prompt_marks = (wire_snap.prompt_marks != state.last_term_prompt_marks)
            .then(|| wire_snap.prompt_marks.clone());
        let images = (wire_snap.images != state.last_term_images).then(|| wire_snap.images.clone());
        state.last_term_rows = Some(wire_snap.lines.clone());
        state.last_term_prompt_marks = wire_snap.prompt_marks;
        state.last_term_images = wire_snap.images;
        state.last_term_push = Some(now);
        let rev = state.rev_log.push(HOST_CLIENT_ID, vec![], vec![]);
        if !new_blobs.is_empty() {
            if sync.blobs.len() + new_blobs.len() > 128 {
                sync.blobs.clear();
            }
            sync.blobs.extend(new_blobs);
        }
        let title = if term.title.is_empty() {
            None
        } else {
            Some(term.title.clone())
        };
        let exited = term.exited;
        drop(sync);
        hub.broadcast_to_subscribers(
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
                    cursor_shape: wire_snap.cursor_shape,
                    dirty_rows,
                    modes: wire_snap.modes,
                    cwd: wire_snap.cwd,
                    scrollback_count: wire_snap.scrollback_count,
                    prompt_marks,
                    images,
                },
            },
        );
    }

    /// Forward an OSC 52 clipboard write emitted by local terminal `term_id` to
    /// all subscribed remote multiplexer clients.
    pub(super) fn multiplexer_host_on_terminal_clipboard(
        &self,
        term_id: u64,
        selection: &str,
        text: &str,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(term) = self.terminals.get(&term_id) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&term.buffer_name) else {
            return;
        };
        let sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let buf_id = doc.id;
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TermClipboard {
                buf_id,
                selection: selection.to_string(),
                text: text.to_string(),
            },
        );
    }

    /// Broadcast buffer creation/update/removal to all connected clients.
    pub(super) fn multiplexer_host_on_buffer_added(&self, buf_id: BufferId) {
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.sync.lock().unwrap().announced_buffers.insert(buf_id);
            host.hub.broadcast_all(ServerMsg::BufferAdded { summary });
            self.multiplexer_host_on_tab_groups_changed();
        }
    }

    pub(super) fn multiplexer_host_on_buffer_updated(&self, buf_id: BufferId) {
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
    }

    pub(super) fn multiplexer_host_on_buffer_removed(&self, buf_id: BufferId) {
        if let Some(host) = &self.multiplexer_host {
            {
                let mut sync = host.sync.lock().unwrap();
                sync.buffers.remove(&buf_id);
                sync.announced_buffers.remove(&buf_id);
            }
            host.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
            self.multiplexer_host_on_tab_groups_changed();
        }
    }

    /// Broadcast updated workspace tab groups to `"tab_groups"`-capable clients
    /// whenever the host's tab groups or split-pane layouts actually changed.
    pub(super) fn multiplexer_host_on_tab_groups_changed(&self) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let tab_groups = self.multiplexer_list_tab_groups();
        let mut missing_bufs: Vec<BufferId> = Vec::new();
        {
            let mut sync = host.sync.lock().unwrap();
            if sync.suppress_host_broadcast {
                return;
            }
            for g in &tab_groups {
                for (_, buf_id) in g.layout.leaves() {
                    if sync.announced_buffers.insert(buf_id) {
                        missing_bufs.push(buf_id);
                    }
                }
            }
            if missing_bufs.is_empty()
                && sync.last_broadcast_tab_groups.as_ref() == Some(&tab_groups)
            {
                return;
            }
            sync.last_broadcast_tab_groups = Some(tab_groups.clone());
        }
        for buf_id in missing_bufs {
            if let Some(summary) = self.multiplexer_summary_for_id(buf_id) {
                host.hub.broadcast_all(ServerMsg::BufferAdded { summary });
            }
        }
        host.hub.broadcast_tab_groups(tab_groups);
    }

    pub(super) fn doc_by_name(&self, name: &str) -> Option<&Document> {
        if self.active.name == name {
            Some(&self.active)
        } else {
            self.inactive.iter().find(|d| d.name == name)
        }
    }

    // ── Foreground request dispatcher ───────────────────────────────────────

    fn handle_multiplexer_host_request(
        &mut self,
        req: MultiplexerHostRequest,
        cx: &mut Context<Self>,
    ) {
        match req {
            MultiplexerHostRequest::ListBuffers(reply) => {
                let list = self.multiplexer_list_buffers();
                let _ = reply.send(list);
            }
            MultiplexerHostRequest::ListTabGroups(reply) => {
                let groups = self.multiplexer_list_tab_groups();
                let _ = reply.send(groups);
            }
            MultiplexerHostRequest::ListBuffersAndTabGroups(reply) => {
                let list = self.multiplexer_list_buffers();
                let groups = self.multiplexer_list_tab_groups();
                let _ = reply.send((list, groups));
            }
            MultiplexerHostRequest::GetThemePalette(reply) => {
                let palette = cx.global::<crate::theme::Theme>().to_wire_palette();
                let _ = reply.send(palette);
            }
            MultiplexerHostRequest::Subscribe {
                client_id,
                buf_id,
                last_seen_rev,
                viewport,
                reply,
            } => {
                let res = self.multiplexer_subscribe(client_id, buf_id, last_seen_rev, viewport);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::ReadBufferBytes {
                buf_id,
                offset,
                len,
                reply,
            } => {
                let res = self.multiplexer_read_buffer_bytes(buf_id, offset, len);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::UploadBufferImage {
                buf_id,
                filename,
                bytes,
                reply,
            } => {
                let res = self.multiplexer_upload_buffer_image(buf_id, &filename, &bytes, cx);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::ClientMsg {
                client_id,
                perms,
                msg,
                reply,
            } => {
                let res = self.multiplexer_handle_client_msg(client_id, &perms, msg, cx);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::TermInput {
                client_id,
                buf_id,
                bytes,
            } => {
                if let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    if let Some(tid) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                        .map(|t| t.id)
                    {
                        self.terminal_input_remote(tid, bytes, cx);
                    }
                }
            }
            MultiplexerHostRequest::ClientUnsubscribed { client_id, buf_id } => {
                let resize = self.multiplexer_host.as_ref().and_then(|host| {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    sync.buffers
                        .get_mut(&buf_id)
                        .and_then(|state| state.term_resize.on_remote_leave(policy, client_id))
                });
                if let Some((c, r)) = resize {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
            }
            MultiplexerHostRequest::ClientSuspended(client_id) => {
                let mut resizes: Vec<(BufferId, u16, u16)> = Vec::new();
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    for (&buf_id, state) in sync.buffers.iter_mut() {
                        if let Some((c, r)) = state.term_resize.on_remote_leave(policy, client_id) {
                            resizes.push((buf_id, c, r));
                        }
                    }
                }
                for (buf_id, c, r) in resizes {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
            }
            MultiplexerHostRequest::ClientDisconnected(client_id) => {
                let mut resizes: Vec<(BufferId, u16, u16)> = Vec::new();
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    for (&buf_id, state) in sync.buffers.iter_mut() {
                        if let Some((c, r)) = state.term_resize.on_remote_leave(policy, client_id) {
                            resizes.push((buf_id, c, r));
                        }
                    }
                    sync.pending_prompts
                        .retain(|_, p| p.client_id() != client_id);
                    sync.pending_transients
                        .retain(|_, t| t.client_id != client_id);
                }
                for (buf_id, c, r) in resizes {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::OwnerResolved {
                user_id,
                login,
                is_tagged,
            } => {
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    sync.owner_user_id = user_id;
                    sync.owner_login = login;
                    sync.host_is_tagged = is_tagged;
                }
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::StatusChanged => {
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::Log(line) => {
                self.append_to_log_buffer("*multiplexer-log*", &line);
            }
        }
    }

    pub(super) fn multiplexer_list_buffers(&self) -> Vec<BufferSummary> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let sync = host.sync.lock().unwrap();
        let mut out = Vec::new();
        for doc in std::iter::once(&self.active).chain(self.inactive.iter()) {
            if sync.is_buffer_allowed(doc) {
                out.push(self.multiplexer_summary_of(doc, sync.current_rev(doc.id)));
            }
        }
        out
    }

    fn build_wire_pane_layout(
        &self,
        layout: &WindowLayout,
        panes: &[Pane],
        sync: &HostSyncStore,
        is_active_ws: bool,
    ) -> Option<WirePaneLayout> {
        match layout {
            WindowLayout::Leaf(pane_id) => {
                let buf_name = if is_active_ws && *pane_id == self.selected_pane {
                    self.active.name.as_str()
                } else {
                    panes.iter().find(|p| p.id == *pane_id)?.buffer.as_str()
                };
                let doc = self.doc_by_name(buf_name)?;
                if !sync.is_buffer_allowed(doc) {
                    return None;
                }
                Some(WirePaneLayout::Leaf {
                    pane_id: *pane_id,
                    buf_id: doc.id,
                })
            }
            WindowLayout::Split {
                axis, ratio, a, b, ..
            } => {
                let wa = self.build_wire_pane_layout(a, panes, sync, is_active_ws);
                let wb = self.build_wire_pane_layout(b, panes, sync, is_active_ws);
                match (wa, wb) {
                    (Some(a), Some(b)) => Some(WirePaneLayout::Split {
                        vertical: axis.is_vertical(),
                        ratio: *ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }

    /// Snapshot all local host workspace tab groups and their split-pane layouts,
    /// pruning any excluded/private buffers.
    pub(super) fn multiplexer_list_tab_groups(&self) -> Vec<WireTabGroup> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let sync = host.sync.lock().unwrap();
        let mut out = Vec::new();
        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            // Never re-export remote tab groups hosted on another machine.
            if ws.host.is_remote() {
                continue;
            }
            let is_active_ws = ws_idx == self.active_workspace_idx;
            let (layout_ref, panes_ref, raw_selected, raw_zoomed) = if is_active_ws {
                (
                    &self.layout,
                    self.panes.as_slice(),
                    self.selected_pane,
                    self.zoomed_pane(),
                )
            } else {
                (
                    &ws.layout,
                    ws.panes.as_slice(),
                    ws.selected_pane,
                    ws.zoomed_pane,
                )
            };
            let Some(wire_layout) =
                self.build_wire_pane_layout(layout_ref, panes_ref, &sync, is_active_ws)
            else {
                continue;
            };
            let leaves = wire_layout.leaves();
            let Some(&(first_pane_id, _)) = leaves.first() else {
                continue;
            };
            let selected_pane = if wire_layout.contains_pane(raw_selected) {
                raw_selected
            } else {
                first_pane_id
            };
            let zoomed_pane = raw_zoomed
                .filter(|&z| wire_layout.leaf_count() > 1 && wire_layout.contains_pane(z));

            // Compute workspace directory (matching local `titlebar_tabs` priority).
            let mut prioritized: Vec<(usize, &Document, titlebar_menu::BufferTabTier)> = leaves
                .iter()
                .filter_map(|&(pid, bid)| {
                    let doc = self.doc_by_id(bid)?;
                    Some((pid, doc, titlebar_menu::doc_tab_tier(doc)))
                })
                .collect();
            let has_non_placeholder = prioritized
                .iter()
                .any(|(_, _, tier)| *tier != titlebar_menu::BufferTabTier::Placeholder);
            if has_non_placeholder {
                prioritized
                    .retain(|(_, _, tier)| *tier != titlebar_menu::BufferTabTier::Placeholder);
            }
            prioritized.sort_by_key(|(pid, _, tier)| (*tier, *pid));
            let directory = prioritized
                .iter()
                .find_map(|(_, doc, _)| self.doc_directory(doc))
                .map(|p| p.to_string_lossy().into_owned());

            out.push(WireTabGroup {
                id: ws.id,
                active: is_active_ws,
                selected_pane,
                zoomed_pane,
                layout: wire_layout,
                directory,
                show_non_primary: ws.show_non_primary,
            });
        }
        out
    }

    fn multiplexer_subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let host = self
            .multiplexer_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "multiplexer host not active".into()))?;
        let doc = self.doc_by_id(buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        let want_highlights = host.hub.client_allows_syntax_highlights(client_id);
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
                    let latest_rev = deltas
                        .last()
                        .map(|d| d.rev)
                        .unwrap_or_else(|| state.rev_log.current_rev());
                    let had_deltas = !deltas.is_empty();
                    let mut out: Vec<ServerMsg> = deltas
                        .into_iter()
                        .map(|d| ServerMsg::TextDelta {
                            buf_id,
                            rev: d.rev,
                            origin_client: d.origin_client,
                            ack_client_op: None,
                            edits: d.edits.clone(),
                        })
                        .collect();
                    if want_highlights && had_deltas {
                        let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                        out.push(build_syntax_highlights_for_doc(
                            doc, buf_id, latest_rev, 0, end,
                        ));
                    }
                    return Ok(out);
                }
                let rev = state.rev_log.current_rev();
                let meta = build_text_meta(doc);
                let dec = self.build_decorations(doc, &mut sync);
                let mut out = vec![ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text: doc.buffer.full_text(),
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                }];
                if want_highlights {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    out.push(build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end));
                }
                Ok(out)
            }
            BufferKind::Terminal => {
                let term = self
                    .terminals
                    .values()
                    .find(|t| t.buffer_name == doc.name)
                    .ok_or((ErrorCode::BufferNotFound, "terminal disappeared".into()))?;
                let mut new_blobs = HashMap::new();
                let snap = snapshot_terminal(term, &mut new_blobs);
                let state = sync.buf_state(buf_id);
                state.last_term_rows = Some(snap.lines.clone());
                state.last_term_prompt_marks = snap.prompt_marks.clone();
                state.last_term_images = snap.images.clone();
                let rev = state.rev_log.current_rev();
                if !new_blobs.is_empty() {
                    if sync.blobs.len() + new_blobs.len() > 128 {
                        sync.blobs.clear();
                    }
                    sync.blobs.extend(new_blobs);
                }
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
                if sheet >= grid.wb.sheets().len() {
                    return Err((
                        ErrorCode::InvalidRequest,
                        format!("sheet index {sheet} out of range"),
                    ));
                }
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
                    }) => (
                        byte_offset,
                        byte_len.min(crate::multiplexer::MAX_EDIT_BYTES),
                    ),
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

    fn multiplexer_read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let host = self
            .multiplexer_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "multiplexer host not active".into()))?;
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

    fn multiplexer_handle_client_msg(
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
            } => self.multiplexer_apply_text_edit(
                client_id,
                buf_id,
                base_rev,
                client_op_id,
                &edits,
                cx,
            ),

            ClientMsg::TextUndo { buf_id, redo } => {
                self.multiplexer_apply_selective_undo_or_redo(client_id, buf_id, redo, cx)
            }

            ClientMsg::UpdateViewport { buf_id, viewport } => {
                match self.multiplexer_subscribe(client_id, buf_id, None, Some(viewport)) {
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
            } => self.multiplexer_apply_grid_op(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => self.multiplexer_apply_hex_edit(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::TermResize { buf_id, cols, rows } => {
                self.multiplexer_apply_term_resize(client_id, buf_id, cols, rows, cx);
                Vec::new()
            }

            ClientMsg::TermPaste { buf_id, text } => {
                if !text.is_empty()
                    && let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    if let Some(tid) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                        .map(|t| t.id)
                    {
                        self.terminal_paste_text_remote(tid, &text, cx);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermMouse {
                buf_id,
                button,
                kind,
                col,
                row,
                modifiers,
            } => {
                if let Some((btn, ev, mods)) = wire_mouse_to_rustty(button, kind, modifiers)
                    && let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    if ev == rustty::MouseEventKind::Press {
                        self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    }
                    if let Some(t) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                    {
                        t.send_mouse(btn, ev, col, row, mods);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermFocus { buf_id, focused } => {
                if let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    if focused {
                        self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    }
                    if let Some(t) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                    {
                        t.send_focus(focused);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermScroll {
                buf_id,
                req_id,
                display_offset,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                if perms.can_edit {
                    t.session().set_display_offset(display_offset);
                    cx.notify();
                }
                let snap = t.session().snapshot_at_offset(display_offset);
                let (lines, prompt_marks) = snapshot_rows_and_marks(&snap);
                vec![ServerMsg::TermScrollbackPage {
                    buf_id,
                    req_id,
                    display_offset: snap.display_offset,
                    scrollback_count: snap.scrollback_count,
                    lines,
                    prompt_marks,
                }]
            }

            ClientMsg::TermSearch {
                buf_id,
                req_id,
                query,
                case_sensitive,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                let scrollback_count = t
                    .session()
                    .with_terminal(|term, _| term.active_screen().scrollback.len());
                let matches = if query.is_empty() {
                    Vec::new()
                } else {
                    t.search_matches(&query, case_sensitive)
                        .into_iter()
                        .take(5000)
                        .map(|m| WireTermSearchMatch {
                            line: m.line,
                            start_col: m.start_col,
                            length: m.length,
                        })
                        .collect()
                };
                vec![ServerMsg::TermSearchResults {
                    buf_id,
                    req_id,
                    scrollback_count,
                    matches,
                }]
            }

            ClientMsg::TermPromptNav {
                buf_id,
                req_id,
                direction,
                current_display_offset,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                let (display_offset, output, message) = crate::terminal::prompt_nav_for_session(
                    t.session(),
                    direction,
                    current_display_offset,
                );
                vec![ServerMsg::TermPromptNavResult {
                    buf_id,
                    req_id,
                    display_offset,
                    output,
                    message,
                }]
            }

            ClientMsg::TermResolveLink {
                buf_id,
                req_id,
                row,
                col,
                display_offset,
            } => {
                let target_res = self
                    .doc_by_id(buf_id)
                    .filter(|doc| {
                        self.multiplexer_host
                            .as_ref()
                            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                    })
                    .and_then(|doc| {
                        let name = doc.name.as_str();
                        self.terminals.values().find(|t| t.buffer_name == name)
                    })
                    .and_then(|t| {
                        let fallback = PathBuf::from(&self.process_cwd);
                        t.link_at_viewport_offset(row, col, display_offset, &fallback)
                    });
                match target_res {
                    Some((target, start_col, end_col)) => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col,
                        end_col,
                        target: Some(wire_link_from_term_target(target)),
                    }],
                    None => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: col,
                        end_col: col,
                        target: None,
                    }],
                }
            }

            ClientMsg::SpawnTerminal { name, directory } => {
                self.multiplexer_spawn_terminal_inactive(name, directory, cx)
            }

            ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id,
                top_line,
                h_scroll,
            } => {
                self.multiplexer_handle_buffer_scroll(
                    buf_id,
                    tab_group_id,
                    pane_id,
                    top_line,
                    h_scroll,
                    cx,
                );
                Vec::new()
            }

            ClientMsg::SplitPane {
                tab_group_id,
                pane_id,
                buf_id,
                vertical,
                ratio,
                action,
            } => self.multiplexer_handle_split_pane(
                perms,
                tab_group_id,
                pane_id,
                buf_id,
                vertical,
                ratio,
                action,
                cx,
            ),

            ClientMsg::ClosePane {
                tab_group_id,
                pane_id,
            } => self.multiplexer_handle_close_pane(tab_group_id, pane_id, cx),

            ClientMsg::NewTabGroup {
                action,
                arg,
                directory,
            } => self.multiplexer_handle_new_tab_group(perms, action, arg, directory, cx),

            ClientMsg::CloseTabGroup { tab_group_id } => {
                self.multiplexer_handle_close_tab_group(tab_group_id, cx)
            }

            ClientMsg::SpecialAction {
                buf_id,
                action,
                point,
            } => self.multiplexer_apply_special_action(client_id, perms, buf_id, action, point, cx),

            ClientMsg::PromptResponse { prompt_id, answer } => {
                self.multiplexer_handle_prompt_response(client_id, perms, prompt_id, answer, cx)
            }

            ClientMsg::TransientInvoke {
                transient_id,
                buf_id,
                command,
                point,
            } => self.multiplexer_handle_transient_invoke(
                client_id,
                transient_id,
                buf_id,
                &command,
                point,
                cx,
            ),

            ClientMsg::TransientDismiss { transient_id } => {
                self.multiplexer_handle_transient_dismiss(client_id, transient_id);
                Vec::new()
            }

            ClientMsg::SaveBuffer { buf_id } => self.multiplexer_save_buffer_by_id(buf_id, cx),

            ClientMsg::SaveBufferAs { buf_id, path } => {
                self.multiplexer_save_buffer_as_by_id(buf_id, &path, cx)
            }

            ClientMsg::OpenFile { path } => self.multiplexer_open_file_inactive(&path, cx),

            ClientMsg::OpenMagit { directory } => {
                self.multiplexer_open_magit_inactive(client_id, directory, cx)
            }

            ClientMsg::KillBuffer { buf_id } => {
                let allowed_name = self.doc_by_id(buf_id).and_then(|d| {
                    let ok = self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(d));
                    ok.then(|| d.name.clone())
                });
                if let Some(name) = allowed_name {
                    self.with_suppressed_host_broadcast(|ed| {
                        ed.close_empty_panes_showing_buffer(&name);
                        if name == ed.active.name {
                            ed.close_active_buffer_without_confirm(cx);
                        } else {
                            ed.kill_buffer_named(&name, cx);
                        }
                    });
                    self.sync_tab_groups();
                    cx.notify();
                    Vec::new()
                } else {
                    vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer not found or private".into(),
                        client_op_id: None,
                    }]
                }
            }

            ClientMsg::RenameBuffer { buf_id, name } => {
                let allowed_name = self.doc_by_id(buf_id).and_then(|d| {
                    let ok = self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(d));
                    ok.then(|| d.name.clone())
                });
                let Some(old_name) = allowed_name else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer not found or private".into(),
                        client_op_id: None,
                    }];
                };
                match self.rename_buffer_named(&old_name, &name, cx) {
                    Ok(()) => Vec::new(),
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }

            ClientMsg::ListCommands {
                req_id,
                buf_id,
                query,
            } => {
                let commands = self.multiplexer_list_commands(buf_id, query.as_deref());
                vec![ServerMsg::CommandList { req_id, commands }]
            }

            ClientMsg::RequestHighlights {
                buf_id,
                start_byte,
                end_byte,
            } => {
                let Some(host) = &self.multiplexer_host else {
                    return Vec::new();
                };
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let rev = {
                    let sync = host.sync.lock().unwrap();
                    if !sync.is_buffer_allowed(doc) {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "buffer is private".into(),
                            client_op_id: None,
                        }];
                    }
                    sync.current_rev(buf_id)
                };
                let capped_end =
                    end_byte.min(start_byte.saturating_add(MAX_REQUEST_HIGHLIGHT_BYTES));
                vec![build_syntax_highlights_for_doc(
                    doc, buf_id, rev, start_byte, capped_end,
                )]
            }

            ClientMsg::LspRequest {
                req_id,
                buf_id,
                point,
                kind,
            } => {
                let result = self.multiplexer_handle_lsp_request(buf_id, point, kind);
                vec![ServerMsg::LspResponse { req_id, result }]
            }

            ClientMsg::EvalCommand {
                command,
                args,
                buf_id,
                tab_group_id,
            } if perms.can_eval_commands => {
                let expr = if args.is_empty() {
                    format!("({command})")
                } else {
                    let quoted: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
                    format!("({command} {})", quoted.join(" "))
                };
                let target_buf_id = buf_id.unwrap_or(self.active.id);
                self.multiplexer_eval_and_intercept_ex(
                    client_id,
                    target_buf_id,
                    None,
                    &expr,
                    None,
                    tab_group_id,
                    true,
                    cx,
                )
            }

            _ => Vec::new(),
        }
    }

    // ── Text edits on active OR inactive documents without stealing focus ───

    fn multiplexer_apply_text_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        incoming: &[ByteEdit],
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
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

        let prose_dec = if let Some(doc) = self.doc_by_id(buf_id)
            && (doc.prose.is_some()
                || super::multiplexer_client::is_prose_major_mode(doc.modes.major()))
        {
            let mut sync = sync_arc.lock().unwrap();
            let dec = self.build_decorations(doc, &mut sync);
            let st = sync.buf_state(buf_id);
            if dec.prose_images != st.last_prose_images {
                st.last_prose_images = dec.prose_images.clone();
                Some(dec)
            } else {
                None
            }
        } else {
            None
        };

        hub.broadcast_to_subscribers_except(
            buf_id,
            Some(client_id),
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: None,
                edits: applied.clone(),
            },
        );
        if let Some(dec) = prose_dec.clone() {
            hub.broadcast_to_subscribers_except(
                buf_id,
                Some(client_id),
                ServerMsg::DecorationsDelta {
                    buf_id,
                    rev,
                    decorations: Box::new(dec),
                },
            );
        }
        let hl_msg = if hub.has_syntax_highlight_subscribers(buf_id) {
            self.doc_by_id(buf_id).map(|doc| {
                let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end)
            })
        } else {
            None
        };
        if let Some(hl) = hl_msg.clone() {
            hub.broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
        }
        cx.notify();
        let mut reply = vec![ServerMsg::TextDelta {
            buf_id,
            rev,
            origin_client: client_id,
            ack_client_op: Some(client_op_id),
            edits: applied,
        }];
        if let Some(dec) = prose_dec {
            reply.push(ServerMsg::DecorationsDelta {
                buf_id,
                rev,
                decorations: Box::new(dec),
            });
        }
        if let Some(hl) = hl_msg
            && hub.client_allows_syntax_highlights(client_id)
        {
            reply.push(hl);
        }
        reply
    }

    fn multiplexer_list_commands(
        &self,
        buf_id: Option<BufferId>,
        query: Option<&str>,
    ) -> Vec<WireCommandInfo> {
        let mut mode_keys: HashMap<String, (String, String)> = HashMap::new();
        if let Some(id) = buf_id
            && let Some(doc) = self.doc_by_id(id)
            && self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
        {
            let mut mode_names: Vec<&str> = Vec::new();
            if let Some(special) = doc.special.as_deref() {
                mode_names.push(special);
            }
            for name in doc.modes.resolution_order_with(self.keymap.global_minors()) {
                if !mode_names.contains(&name) {
                    mode_names.push(name);
                }
            }
            for mode in mode_names {
                if let Some(bindings) = self.keymap.mode_bindings(mode) {
                    let mut pairs: Vec<(&String, &String)> = bindings.iter().collect();
                    pairs.sort_by_key(|(k, _)| *k);
                    for (seq, expr) in pairs {
                        let trimmed = expr.trim();
                        if let Some(inner) = trimmed
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .map(str::trim)
                            && !inner.is_empty()
                            && !inner.contains(char::is_whitespace)
                        {
                            mode_keys
                                .entry(inner.to_string())
                                .or_insert_with(|| (seq.clone(), mode.to_string()));
                        }
                    }
                }
            }
        }

        let scheme_docs: HashMap<&str, &str> = crate::runtime::builtin_docs()
            .iter()
            .map(|d| (d.name.as_str(), d.doc.as_str()))
            .collect();
        let lookup_doc = |name: &str| -> Option<String> {
            crate::script::rust_doc(name)
                .or_else(|| scheme_docs.get(name).copied())
                .map(|s| s.lines().next().unwrap_or(s).trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let mut names: HashSet<String> = self.script.command_names().iter().cloned().collect();
        for cmd in self.script.registered_commands() {
            names.insert(cmd);
        }
        for cmd in mode_keys.keys() {
            names.insert(cmd.clone());
        }

        let q = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut out: Vec<WireCommandInfo> = names
            .into_iter()
            .filter_map(|name| {
                let doc = lookup_doc(&name);
                let (key, mode) = match mode_keys.get(&name) {
                    Some((k, m)) => (Some(k.clone()), Some(m.clone())),
                    None => (None, None),
                };
                if let Some(ref q) = q {
                    let matches_name = name.to_ascii_lowercase().contains(q);
                    let matches_doc = doc
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(q));
                    let matches_key = key
                        .as_deref()
                        .is_some_and(|k| k.to_ascii_lowercase().contains(q));
                    if !matches_name && !matches_doc && !matches_key {
                        return None;
                    }
                }
                Some(WireCommandInfo {
                    name,
                    doc,
                    key,
                    mode,
                })
            })
            .collect();

        // When searching, rank exact/prefix name matches first; otherwise put mode-bound
        // commands first (contextual mobile toolbar), then alphabetical.
        out.sort_by(|a, b| {
            if let Some(ref q) = q {
                let rank = |name: &str| -> u8 {
                    let lower = name.to_ascii_lowercase();
                    if lower == *q {
                        0
                    } else if lower.starts_with(q.as_str()) {
                        1
                    } else if lower.contains(q.as_str()) {
                        2
                    } else {
                        3
                    }
                };
                rank(&a.name)
                    .cmp(&rank(&b.name))
                    .then_with(|| b.key.is_some().cmp(&a.key.is_some()))
                    .then_with(|| a.name.cmp(&b.name))
            } else {
                b.key
                    .is_some()
                    .cmp(&a.key.is_some())
                    .then_with(|| a.name.cmp(&b.name))
            }
        });
        out.truncate(500);
        out
    }

    fn multiplexer_apply_selective_undo_or_redo(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        redo: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let edits = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return Vec::new();
            };
            let mut sync = sync_arc.lock().unwrap();
            if !sync.is_buffer_allowed(doc) || doc.read_only {
                return Vec::new();
            }
            let prepared = if redo {
                sync.buf_state(buf_id)
                    .rev_log
                    .prepare_selective_redo(client_id)
            } else {
                sync.buf_state(buf_id)
                    .rev_log
                    .prepare_selective_undo(client_id)
            };
            let Some(edits) = prepared else {
                return Vec::new();
            };
            if let Some(narrow) = &doc.narrow {
                for e in &edits {
                    if e.start < narrow.start || e.end > narrow.end {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::ReadOnlyOrNarrowed,
                            message: if redo {
                                "redo falls outside buffer narrowing".into()
                            } else {
                                "undo falls outside buffer narrowing".into()
                            },
                            client_op_id: None,
                        }];
                    }
                }
            }
            edits
        };

        sync_arc.lock().unwrap().suppress_host_broadcast = true;
        let (applied, inverse) = self.apply_document_text_edits(buf_id, &edits);
        sync_arc.lock().unwrap().suppress_host_broadcast = false;

        let rev = {
            let mut sync = sync_arc.lock().unwrap();
            let log = &mut sync.buf_state(buf_id).rev_log;
            if redo {
                log.push_redo(client_id, applied.clone(), inverse)
            } else {
                log.push_undo(client_id, applied.clone(), inverse)
            }
        };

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
        self.multiplexer_host_broadcast_highlights(buf_id);
        cx.notify();
        Vec::new()
    }

    /// Mutate `Document` `buf_id` in place whether it is `self.active` or inside
    /// `self.inactive`, keeping rope, highlighter, overlays, cursor, markers,
    /// panes, and narrowing consistent without ever switching active buffers.
    fn apply_document_text_edits(
        &mut self,
        buf_id: BufferId,
        edits: &[ByteEdit],
    ) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
        let is_active = self.active.id == buf_id;
        let doc_name = match self.doc_by_id(buf_id) {
            Some(d) => d.name.clone(),
            None => return (Vec::new(), Vec::new()),
        };
        let mut applied = Vec::with_capacity(edits.len());
        let mut inverse = Vec::with_capacity(edits.len());

        if let Some(doc) = self.doc_by_id_mut(buf_id) {
            for e in edits {
                let len = doc.buffer.len();
                let s = doc.buffer.snap(e.start.min(len));
                let old_end = doc.buffer.snap(e.end.min(len)).max(s);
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

                let applied_edit = ByteEdit::new(s, old_end, e.text.clone());
                doc.selected_range = crate::multiplexer::ot::transform_pos(
                    doc.selected_range.start,
                    &applied_edit,
                    true,
                )
                    ..crate::multiplexer::ot::transform_pos(
                        doc.selected_range.end,
                        &applied_edit,
                        true,
                    );

                if let Some(narrow) = &mut doc.narrow {
                    let d = applied_edit.delta();
                    narrow.end = (narrow.end as isize + d).max(narrow.start as isize) as usize;
                }

                let line_delta = e.text.matches('\n').count() as isize - removed_newlines as isize;
                let start_line = doc.buffer.byte_to_position(s).0;
                doc.overlays.adjust_for_edit(
                    s,
                    old_end,
                    e.text.len(),
                    line_delta,
                    start_line,
                    false,
                );

                if let Some((start_byte, old_end_byte, start_point, old_end_point)) = positions {
                    let new_end_byte = start_byte + e.text.len();
                    let new_end_point = doc.buffer.point_at(new_end_byte);
                    if let Some(h) = doc.highlighter.as_mut() {
                        h.apply_edit(&highlights::highlight::Edit {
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
        }

        // Keep other panes viewing this buffer (and active markers/Vim/Emacs positions) in sync.
        let new_doc_len = self.doc_by_id(buf_id).map(|d| d.buffer.len()).unwrap_or(0);
        for edit in &applied {
            for pane in self.panes.iter_mut().filter(|p| p.buffer == doc_name) {
                pane.point =
                    crate::multiplexer::ot::transform_pos(pane.point, edit, true).min(new_doc_len);
            }
            if is_active {
                self.script
                    .adjust_markers(edit.start, edit.end, edit.text.len());
                self.shift_vim_positions(edit.start, edit.end, edit.text.len());
                self.emacs_shift_positions(edit.start, edit.end, edit.text.len());
            }
        }

        if is_active {
            self.lines.clear();
        }
        // Keep host language servers in sync with remote edits.
        if let Some((uri, text)) = self
            .doc_by_id(buf_id)
            .map(|d| (document_uri(d), d.buffer.full_text()))
        {
            self.lsp_sync_document(&uri, &text);
        }
        inverse.reverse();
        (applied, inverse)
    }

    // ── Grid mutations by BufferId + formula recalc ─────────────────────────

    fn multiplexer_apply_grid_op(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: GridMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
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

        let sheet_count = grid.wb.sheets().len();
        let req_sheet = match &op {
            GridMutation::SetCell { sheet, .. }
            | GridMutation::ClearRange { sheet, .. }
            | GridMutation::InsertRows { sheet, .. }
            | GridMutation::DeleteRows { sheet, .. }
            | GridMutation::InsertCols { sheet, .. }
            | GridMutation::DeleteCols { sheet, .. }
            | GridMutation::SortCol { sheet, .. }
            | GridMutation::SetCellStyle { sheet, .. }
            | GridMutation::RenameSheet { sheet, .. }
            | GridMutation::DeleteSheet { sheet } => Some(*sheet),
            GridMutation::AddSheet { .. } => None,
        };
        if let Some(s) = req_sheet
            && s >= sheet_count
        {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("sheet index {s} out of range (sheets={sheet_count})"),
                client_op_id: Some(client_op_id),
            }];
        }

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
                let stored = grid::formula::stored_input(&input);
                if sheets::formula::engine::is_formula(&stored) {
                    grid.had_formulas = true;
                }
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
                for r in row_start..row_end.min(row_start.saturating_add(10_000)) {
                    for c in col_start..col_end.min(col_start.saturating_add(256)) {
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
                apply_wire_cell_style(&mut fmt, &style);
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
            let src = MultiplexerGridSource {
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

        let delta = GridAppliedDelta {
            sheet: sheet_idx,
            cells,
            meta,
            invalidate_viewport,
        };
        hub.broadcast_to_subscribers_except(
            buf_id,
            Some(client_id),
            ServerMsg::GridDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: None,
                delta: delta.clone(),
            },
        );
        cx.notify();
        vec![ServerMsg::GridDelta {
            buf_id,
            rev,
            origin_client: client_id,
            ack_client_op: Some(client_op_id),
            delta,
        }]
    }

    // ── Hex mutations by BufferId ───────────────────────────────────────────

    fn multiplexer_apply_hex_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: HexMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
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

        let decoded = match op.decode_checked(crate::multiplexer::MAX_EDIT_BYTES) {
            Ok(d) => d,
            Err((code, message)) => {
                return vec![ServerMsg::Error {
                    code,
                    message,
                    client_op_id: Some(client_op_id),
                }];
            }
        };
        let cursor = hex.view.cursor;
        match decoded {
            crate::multiplexer::protocol::DecodedHexMutation::Overwrite { offset, bytes } => {
                let start = offset.min(hex.data.len());
                let remove = bytes.len().min(hex.data.len().saturating_sub(start));
                hex.data.splice(start, remove, &bytes, cursor);
            }
            crate::multiplexer::protocol::DecodedHexMutation::Insert { offset, bytes } => {
                let start = offset.min(hex.data.len());
                hex.data.splice(start, 0, &bytes, cursor);
            }
            crate::multiplexer::protocol::DecodedHexMutation::Delete { offset, len } => {
                let start = offset.min(hex.data.len());
                let remove = len.min(hex.data.len().saturating_sub(start));
                hex.data.splice(start, remove, &[], cursor);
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

        hub.broadcast_to_subscribers_except(
            buf_id,
            Some(client_id),
            ServerMsg::HexDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: None,
                op: op.clone(),
                new_len,
            },
        );
        cx.notify();
        vec![ServerMsg::HexDelta {
            buf_id,
            rev,
            origin_client: client_id,
            ack_client_op: Some(client_op_id),
            op,
            new_len,
        }]
    }

    // ── Terminal resize with configurable policy ────────────────────────────

    fn multiplexer_resize_terminal_buf(
        &mut self,
        buf_id: BufferId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.doc_by_id(buf_id).map(|d| d.name.clone()) else {
            return;
        };
        let cell_w = (f32::from(self.char_width).max(1.0)) as u16;
        let cell_h = (f32::from(self.line_height).max(1.0)) as u16;
        let resized_tid = self
            .terminals
            .values_mut()
            .find(|t| t.buffer_name == name)
            .and_then(|term| {
                let before = term.size();
                term.resize(cols as usize, rows as usize, cell_w, cell_h);
                (term.size() != before).then_some(term.id)
            });
        if let Some(tid) = resized_tid {
            self.multiplexer_host_on_terminal_wakeup(tid, cx);
            cx.notify();
        }
    }

    /// Update the live terminal resize policy and immediately reconcile any
    /// tracked terminals to the new policy's target dimensions.
    pub(super) fn multiplexer_host_set_resize_policy(
        &mut self,
        policy: TerminalResizePolicy,
        cx: &mut Context<Self>,
    ) {
        let resizes: Vec<(BufferId, u16, u16)> = {
            let Some(host) = &self.multiplexer_host else {
                return;
            };
            let mut sync = host.sync.lock().unwrap();
            sync.resize_policy = policy;
            sync.buffers
                .iter()
                .filter_map(|(&buf_id, state)| {
                    state
                        .term_resize
                        .current_target(policy)
                        .map(|(c, r)| (buf_id, c, r))
                })
                .collect()
        };
        for (buf_id, c, r) in resizes {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    /// Route a desktop GUI terminal pane's layout fit through the multiplexer
    /// resize tracker so routine repaints never clobber an active remote client.
    pub(super) fn multiplexer_host_on_local_term_fit(
        &mut self,
        term_id: u64,
        cols: usize,
        rows: usize,
        cell_w: u16,
        cell_h: u16,
    ) -> bool {
        let Some(host) = &self.multiplexer_host else {
            if let Some(t) = self.terminals.get_mut(&term_id) {
                let before = t.size();
                t.resize(cols, rows, cell_w, cell_h);
                return t.size() != before;
            }
            return false;
        };
        let Some(buf_name) = self.terminals.get(&term_id).map(|t| t.buffer_name.clone()) else {
            return false;
        };
        let Some(doc) = self.doc_by_name(&buf_name) else {
            return false;
        };
        let buf_id = doc.id;
        let target = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                Some((
                    cols.clamp(1, u16::MAX as usize) as u16,
                    rows.clamp(1, u16::MAX as usize) as u16,
                ))
            } else {
                let policy = sync.resize_policy;
                sync.buf_state(buf_id).term_resize.on_host_fit(
                    policy,
                    cols.clamp(1, u16::MAX as usize) as u16,
                    rows.clamp(1, u16::MAX as usize) as u16,
                )
            }
        };
        let Some((c, r)) = target else {
            return false;
        };
        if let Some(t) = self.terminals.get_mut(&term_id) {
            let before = t.size();
            t.resize(c as usize, r as usize, cell_w, cell_h);
            return t.size() != before;
        }
        false
    }

    /// Called when the local desktop user interacts (types, pastes, clicks) in
    /// local terminal `term_id`: under `Active` policy, hands PTY sizing back
    /// to the desktop pane's measured dimensions.
    pub(super) fn multiplexer_host_on_local_term_interaction(
        &mut self,
        term_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(buf_name) = self.terminals.get(&term_id).map(|t| t.buffer_name.clone()) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&buf_name) else {
            return;
        };
        let buf_id = doc.id;
        let target = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let policy = sync.resize_policy;
            sync.buf_state(buf_id)
                .term_resize
                .on_host_interaction(policy)
        };
        if let Some((c, r)) = target {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    /// Called when remote `client_id` interacts with terminal `buf_id`: under
    /// `Active` policy, reclaims PTY sizing to that client's last reported size.
    fn multiplexer_host_on_remote_term_interaction(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) {
        let target = self.multiplexer_host.as_ref().and_then(|host| {
            let mut sync = host.sync.lock().unwrap();
            let policy = sync.resize_policy;
            sync.buffers
                .get_mut(&buf_id)
                .and_then(|state| state.term_resize.on_remote_interaction(policy, client_id))
        });
        if let Some((c, r)) = target {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    fn multiplexer_apply_term_resize(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let target_size = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let policy = sync.resize_policy;
            sync.buf_state(buf_id)
                .term_resize
                .on_remote_resize(policy, client_id, cols, rows)
        };
        if let Some((c, r)) = target_size {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    // ── Special buffer actions + non-hijacking prompt/transient forwarding ─

    /// Evaluate `expr` on behalf of remote `client_id` against `buf_id` (if
    /// present and allowed) without hijacking the host user's active buffer,
    /// minibuffer, Helm picker, or transient popup. Any UI surface opened by
    /// `expr` is intercepted and returned as `ServerMsg`s for the requesting
    /// client.
    fn multiplexer_eval_and_intercept(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        self.multiplexer_eval_and_intercept_ex(
            client_id,
            buf_id,
            point_override,
            expr,
            invoked_transient,
            None,
            false,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn multiplexer_eval_and_intercept_ex(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        if allow_layout_changes {
            let target_ws_id = self
                .multiplexer_resolve_host_tab_group(tab_group_id, (buf_id != 0).then_some(buf_id));
            let res = self.with_target_tab_group(target_ws_id, cx, |ed, cx| {
                Ok(ed.multiplexer_eval_and_intercept_inner(
                    client_id,
                    buf_id,
                    point_override,
                    expr,
                    invoked_transient,
                    target_ws_id,
                    true,
                    cx,
                ))
            });
            self.sync_tab_groups();
            return res.unwrap_or_default();
        }
        self.multiplexer_eval_and_intercept_inner(
            client_id,
            buf_id,
            point_override,
            expr,
            invoked_transient,
            tab_group_id,
            false,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn multiplexer_eval_and_intercept_inner(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let target_name = if buf_id != 0 {
            self.doc_by_id(buf_id).and_then(|doc| {
                let allowed = self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
                allowed.then(|| doc.name.clone())
            })
        } else {
            None
        };

        // Snapshot host-local UI panels before running remote Scheme so any
        // panel opened during `expr` is unambiguously remote-originated and
        // never disrupts the host user's own minibuffer, Helm, or transient.
        let saved_mb = self.minibuffer.take();
        let saved_completing = std::mem::take(&mut self.completing_candidates);
        let saved_helm = self.helm.take();
        let saved_transient = self.transient.take();
        let prev_echo_count = self.echo_count;

        if let Some(point) = point_override
            && target_name.is_some()
            && let Some(doc) = self.doc_by_id_mut(buf_id)
        {
            let clamped_pt = point.min(doc.buffer.len());
            doc.selected_range = clamped_pt..clamped_pt;
        }
        let orig_active_id = self.active.id;
        let orig_selected_pane = self.selected_pane;
        let orig_leaf_count = self.layout.leaves().len();
        let target_is_active = self.active.id == buf_id;
        let saved_pane = self
            .panes
            .iter()
            .find(|p| p.id == self.selected_pane)
            .cloned();
        let mut restore_host_focus = !allow_layout_changes;
        let mut restore_selected_pane: Option<usize> = None;
        let saved_active = if allow_layout_changes {
            if !target_is_active && let Some(name) = &target_name {
                if let Some(pid) = self.pane_showing_buffer(name) {
                    restore_selected_pane = Some(orig_selected_pane);
                    self.select_pane(pid, cx);
                    None
                } else if let Some(idx) = self.inactive_index(name) {
                    // Target buffer is not displayed in any pane of this tab
                    // group: temporarily activate it without overwriting the
                    // host user's pane buffer.
                    restore_host_focus = true;
                    let target_doc = self.inactive.remove(idx);
                    Some(std::mem::replace(&mut self.active, target_doc))
                } else {
                    None
                }
            } else {
                None
            }
        } else if !target_is_active
            && let Some(name) = &target_name
            && let Some(idx) = self.inactive_index(name)
        {
            let target_doc = self.inactive.remove(idx);
            Some(std::mem::replace(&mut self.active, target_doc))
        } else {
            None
        };

        self.publish_point();
        let (cmds, eval_err) = self
            .script
            .eval_collecting_within(expr, Duration::from_secs(3));
        let mut saw_transient_quit = false;
        for cmd in cmds {
            if matches!(cmd, crate::script::EditorCommand::TransientQuit) {
                saw_transient_quit = true;
            }
            // Pane splits and window focus stay isolated for SpecialAction /
            // OpenMagit, while explicit `EvalCommand` invocations (like
            // `compile`) are allowed to split/display inside their tab group.
            let cmd = if allow_layout_changes {
                cmd
            } else {
                match cmd {
                    crate::script::EditorCommand::SplitWindowBelow
                    | crate::script::EditorCommand::SplitWindowRight
                    | crate::script::EditorCommand::SplitWindowRightRatio(_)
                    | crate::script::EditorCommand::OtherWindow
                    | crate::script::EditorCommand::SelectWindow(_)
                    | crate::script::EditorCommand::DeleteWindow
                    | crate::script::EditorCommand::DeleteOtherWindows => continue,
                    crate::script::EditorCommand::KillBufferAndWindow => {
                        crate::script::EditorCommand::KillBuffer
                    }
                    other => other,
                }
            };
            self.apply_command(cmd, cx);
        }

        // Intercept any transient, minibuffer, or Helm picker opened by the
        // remote command before restoring host-local UI state.
        let mut replies = Vec::new();
        let opened_transient = self.transient.take();
        let opened_mb = self.minibuffer.take();
        let opened_completing = std::mem::take(&mut self.completing_candidates);
        let opened_helm = self.helm.take();

        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();

            if let Some(tr) = opened_transient {
                if let Some((old_id, _)) = invoked_transient {
                    sync.pending_transients.remove(&old_id);
                }
                let transient_id = sync.next_transient_id;
                sync.next_transient_id += 1;
                let mut allowed_commands = HashSet::new();
                let columns: Vec<WireTransientColumn> = tr
                    .columns
                    .into_iter()
                    .map(|col| WireTransientColumn {
                        title: col.title,
                        rows: col
                            .rows
                            .into_iter()
                            .map(|r| {
                                allowed_commands.insert(r.command.clone());
                                let pretty = pretty_key(&r.key);
                                let key_display = (pretty != r.key).then_some(pretty);
                                let switch_state = parse_transient_switch(&r.label);
                                WireTransientRow {
                                    key: r.key,
                                    key_display,
                                    label: r.label,
                                    command: r.command,
                                    switch_state,
                                }
                            })
                            .collect(),
                    })
                    .collect();
                sync.pending_transients.insert(
                    transient_id,
                    PendingRemoteTransient {
                        client_id,
                        buf_id,
                        sticky: tr.sticky,
                        allowed_commands,
                    },
                );
                replies.push(ServerMsg::TransientOpen {
                    transient_id,
                    buf_id,
                    title: tr.title,
                    sticky: tr.sticky,
                    columns,
                });
            } else if let Some((old_id, was_sticky)) = invoked_transient
                && (!was_sticky || saw_transient_quit)
            {
                sync.pending_transients.remove(&old_id);
                replies.push(ServerMsg::TransientClose {
                    transient_id: old_id,
                });
            }

            if let Some(mb) = opened_mb {
                let prompt_id = sync.next_prompt_id;
                sync.next_prompt_id += 1;
                let (kind, callback, candidates) = match &mb.purpose {
                    MinibufferPurpose::SchemeCompleting(cb) => {
                        let k = if opened_completing.is_empty() {
                            PromptKind::Minibuffer
                        } else {
                            PromptKind::Choice
                        };
                        (k, cb.clone(), opened_completing)
                    }
                    MinibufferPurpose::SchemeCallback(cb)
                    | MinibufferPurpose::SchemeCompletingDynamic(cb)
                    | MinibufferPurpose::SchemeReadFile(cb) => {
                        (PromptKind::Minibuffer, cb.clone(), Vec::new())
                    }
                    MinibufferPurpose::SchemeYesNo(cb) => {
                        (PromptKind::Confirm, cb.clone(), Vec::new())
                    }
                    _ => (PromptKind::Minibuffer, String::new(), Vec::new()),
                };
                if !callback.is_empty() {
                    sync.pending_prompts.insert(
                        prompt_id,
                        PendingRemotePrompt::Minibuffer {
                            client_id,
                            buf_id,
                            tab_group_id,
                            allow_layout_changes,
                            kind,
                            callback,
                        },
                    );
                }
                replies.push(ServerMsg::PromptRequest {
                    prompt_id,
                    buf_id,
                    kind,
                    prompt: mb.prompt.to_string(),
                    initial: (!mb.input.is_empty()).then(|| mb.input.clone()),
                    candidates,
                });
            }

            if let Some(helm) = opened_helm
                && let Some(choice) = helm.into_remote_choice()
            {
                let prompt_id = sync.next_prompt_id;
                sync.next_prompt_id += 1;
                let kind = if choice.candidates.is_empty() {
                    PromptKind::Minibuffer
                } else {
                    PromptKind::Choice
                };
                sync.pending_prompts.insert(
                    prompt_id,
                    PendingRemotePrompt::HelmChoice {
                        client_id,
                        buf_id,
                        tab_group_id,
                        allow_layout_changes,
                        candidate_callbacks: choice.candidate_callbacks,
                        default_callback: choice.default_callback,
                        execute_command: choice.execute_command,
                    },
                );
                replies.push(ServerMsg::PromptRequest {
                    prompt_id,
                    buf_id,
                    kind,
                    prompt: choice.prompt,
                    initial: None,
                    candidates: choice.candidates,
                });
            }
        }

        if allow_layout_changes && replies.is_empty() {
            if let Some(err) = eval_err {
                replies.push(ServerMsg::Echo {
                    message: format!("remote eval error: {err}"),
                });
            } else if self.echo_count != prev_echo_count && !self.status.is_empty() {
                replies.push(ServerMsg::Echo {
                    message: self.status.to_string(),
                });
            }
        }

        // Restore host-local UI panels and active buffer/pane focus (unless
        // `allow_layout_changes` requested keeping the command's layout effect).
        self.minibuffer = saved_mb;
        self.completing_candidates = saved_completing;
        self.helm = saved_helm;
        self.transient = saved_transient;

        if restore_host_focus {
            if let Some(orig_active) = saved_active {
                let orig_id = orig_active.id;
                if self.active.id != orig_id {
                    let mutated_target = std::mem::replace(&mut self.active, orig_active);
                    if !self.inactive.iter().any(|d| d.id == mutated_target.id) {
                        self.inactive.push(mutated_target);
                    }
                }
                if let Some(prev_pane) = saved_pane
                    && let Some(pane) = self.panes.iter_mut().find(|p| p.id == orig_selected_pane)
                {
                    *pane = prev_pane;
                }
                self.publish_point();
            } else if self.active.id != orig_active_id {
                // Even when the remote command ran against the host's active buffer
                // (or `buf_id == 0`), restore the host user's original active buffer
                // and pane if Scheme switched buffers (e.g. `(magit-status-in ...)`).
                if let Some(idx) = self.inactive.iter().position(|d| d.id == orig_active_id) {
                    let orig_active = self.inactive.remove(idx);
                    let opened = std::mem::replace(&mut self.active, orig_active);
                    if !self.inactive.iter().any(|d| d.id == opened.id) {
                        self.inactive.push(opened);
                    }
                }
                if let Some(prev_pane) = saved_pane
                    && let Some(pane) = self.panes.iter_mut().find(|p| p.id == orig_selected_pane)
                {
                    *pane = prev_pane;
                }
                self.publish_point();
            }
        } else if let Some(orig_pid) = restore_selected_pane
            && self.layout.leaves().len() == orig_leaf_count
            && self.selected_pane != orig_pid
            && self.pane(orig_pid).is_some()
            && self.layout.contains(orig_pid)
        {
            self.select_pane(orig_pid, cx);
        }
        cx.notify();
        replies
    }

    fn multiplexer_apply_special_action(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        buf_id: BufferId,
        action: SpecialInput,
        point: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let mode_name = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            doc.special.clone()
        };

        let wrap_expr = |raw: &str| {
            let t = raw.trim();
            if t.starts_with('(') {
                t.to_string()
            } else {
                format!("({t})")
            }
        };
        let expr = match action {
            SpecialInput::Command { name } => {
                if !perms.can_eval_commands {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "command evaluation requires owner permissions".into(),
                        client_op_id: None,
                    }];
                }
                wrap_expr(&name)
            }
            SpecialInput::Key { chord } => {
                let Some(cmd) = mode_name
                    .as_deref()
                    .and_then(|m| self.keymap.resolve_mode(m, &chord))
                    .map(str::to_string)
                else {
                    return Vec::new();
                };
                wrap_expr(&cmd)
            }
        };

        self.multiplexer_eval_and_intercept(client_id, buf_id, Some(point), &expr, None, cx)
    }

    fn multiplexer_handle_transient_invoke(
        &mut self,
        client_id: ClientId,
        transient_id: u64,
        buf_id: BufferId,
        command: &str,
        point: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let (target_buf_id, sticky) = {
            let mut sync = host.sync.lock().unwrap();
            let Some(entry) = sync.pending_transients.get(&transient_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("unknown or expired transient {transient_id}"),
                    client_op_id: None,
                }];
            };
            if entry.client_id != client_id {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "transient belongs to another client".into(),
                    client_op_id: None,
                }];
            }
            if !entry.allowed_commands.contains(command) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("command '{command}' is not in transient {transient_id}"),
                    client_op_id: None,
                }];
            }
            let target_buf_id = if buf_id != 0 { buf_id } else { entry.buf_id };
            let sticky = entry.sticky;
            if !sticky {
                sync.pending_transients.remove(&transient_id);
            }
            (target_buf_id, sticky)
        };

        let expr = format!("({command})");
        self.multiplexer_eval_and_intercept(
            client_id,
            target_buf_id,
            Some(point),
            &expr,
            Some((transient_id, sticky)),
            cx,
        )
    }

    fn multiplexer_handle_transient_dismiss(&mut self, client_id: ClientId, transient_id: u64) {
        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            if sync
                .pending_transients
                .get(&transient_id)
                .is_some_and(|e| e.client_id == client_id)
            {
                sync.pending_transients.remove(&transient_id);
            }
        }
    }

    fn multiplexer_handle_prompt_response(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        prompt_id: u64,
        answer: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let entry = host.sync.lock().unwrap().pending_prompts.remove(&prompt_id);
        let Some(entry) = entry else {
            return Vec::new();
        };
        if entry.client_id() != client_id {
            return Vec::new();
        }
        let Some(ans) = answer else {
            return Vec::new();
        };
        match entry {
            PendingRemotePrompt::Minibuffer {
                buf_id,
                tab_group_id,
                allow_layout_changes,
                kind,
                callback,
                ..
            } => {
                if callback.is_empty() {
                    return Vec::new();
                }
                let final_ans = if kind == PromptKind::Confirm {
                    if matches!(
                        ans.trim().to_ascii_lowercase().as_str(),
                        "y" | "yes" | "true" | "1"
                    ) {
                        "yes".to_string()
                    } else {
                        "no".to_string()
                    }
                } else {
                    ans
                };
                let expr = format!("({callback} {final_ans:?})");
                self.multiplexer_eval_and_intercept_ex(
                    client_id,
                    buf_id,
                    None,
                    &expr,
                    None,
                    tab_group_id,
                    allow_layout_changes,
                    cx,
                )
            }
            PendingRemotePrompt::HelmChoice {
                buf_id,
                tab_group_id,
                allow_layout_changes,
                candidate_callbacks,
                default_callback,
                execute_command,
                ..
            } => {
                if let Some(cb) = candidate_callbacks.get(&ans) {
                    let expr = format!("({cb} {ans:?})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else if !default_callback.is_empty() {
                    let expr = format!("({default_callback} {ans:?})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else if execute_command {
                    if !perms.can_eval_commands {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "command evaluation requires owner permissions".into(),
                            client_op_id: None,
                        }];
                    }
                    let expr = format!("({ans})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Open a file into `self.inactive` on behalf of a remote client without
    /// stealing the host user's active buffer or pane focus.
    fn multiplexer_open_file_inactive(
        &mut self,
        raw_path: &str,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let expanded = crate::util::expand_tilde(raw_path.trim());
        let path = PathBuf::from(&expanded);
        let joined = if path.is_absolute() {
            path
        } else {
            PathBuf::from(&self.process_cwd).join(path)
        };
        let raw_base = joined
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| joined.to_string_lossy().to_string());
        let abs = std::fs::canonicalize(&joined).unwrap_or(joined.clone());
        let base_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.to_string_lossy().to_string());
        if let Some(host) = &self.multiplexer_host {
            let exclude = host.sync.lock().unwrap().exclude_patterns.clone();
            if is_excluded_buffer(&base_name, Some(&abs.to_string_lossy()), &exclude)
                || is_excluded_buffer(&raw_base, Some(raw_path), &exclude)
                || is_excluded_buffer(&raw_base, Some(&joined.to_string_lossy()), &exclude)
            {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("path '{raw_path}' matches sensitive exclusion pattern"),
                    client_op_id: None,
                }];
            }
        }
        // Already open? Ensure it has a tab group when structured tab groups
        // are active, then re-announce its summary without switching focus.
        let existing = self
            .docs()
            .find(|d| d.path.as_deref() == Some(abs.as_path()))
            .map(|d| (d.id, d.name.clone()));
        if let Some((existing_id, existing_name)) = existing {
            if !self.is_single_pane_single_local_ws() {
                self.attach_inactive_buffer_to_new_local_tab_group(existing_name, false);
            }
            self.multiplexer_host_on_buffer_added(existing_id);
            cx.notify();
            return Vec::new();
        }
        const MAX_HOST_OPEN_BYTES: u64 = 64 << 20;
        let bytes = if abs.exists() {
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("stat {}: {e}", abs.display()),
                        client_op_id: None,
                    }];
                }
            };
            if !meta.is_file() {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("refusing to open non-regular file {}", abs.display()),
                    client_op_id: None,
                }];
            }
            if meta.len() > MAX_HOST_OPEN_BYTES {
                return vec![ServerMsg::Error {
                    code: ErrorCode::PayloadTooLarge,
                    message: format!(
                        "file {} exceeds {} MiB limit",
                        abs.display(),
                        MAX_HOST_OPEN_BYTES >> 20
                    ),
                    client_op_id: None,
                }];
            }
            match std::fs::read(&abs) {
                Ok(b) => b,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("read {}: {e}", abs.display()),
                        client_op_id: None,
                    }];
                }
            }
        } else {
            Vec::new()
        };
        let name = self.unique_buffer_name(&base_name, &abs);
        let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
        let mut doc = if is_binary {
            let mut d = make_document(name, Some(abs.clone()), "");
            d.hex = Some(Box::new(hexbuf::HexDoc::new(bytes)));
            d
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            make_document(name, Some(abs.clone()), &text)
        };
        doc.modified = false;
        let new_id = doc.id;
        let doc_name = doc.name.clone();
        self.inactive.push(doc);
        if !self.is_single_pane_single_local_ws() {
            self.attach_inactive_buffer_to_new_local_tab_group(doc_name, false);
        }
        self.reconcile_watches(cx);
        self.multiplexer_host_on_buffer_added(new_id);
        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Spawn a new local terminal buffer into `self.inactive` without changing
    /// host focus, broadcast `BufferAdded`, and return `(buf_id, buffer_name)`.
    fn multiplexer_create_inactive_terminal(
        &mut self,
        requested_name: Option<String>,
        program: Option<&str>,
        directory: Option<String>,
        tab_group_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<(BufferId, String), String> {
        let explicit_name = requested_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let explicit_unique = explicit_name.map(|mut term_name| {
            if self.doc_by_name(&term_name).is_some()
                || self.terminals.values().any(|t| t.buffer_name == term_name)
            {
                let base = term_name.trim_matches('*').to_string();
                let mut n = 2usize;
                loop {
                    let candidate = format!("*{base}-{n}*");
                    if self.doc_by_name(&candidate).is_none()
                        && !self.terminals.values().any(|t| t.buffer_name == candidate)
                    {
                        term_name = candidate;
                        break;
                    }
                    n += 1;
                }
            }
            term_name
        });

        let cwd = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(|d| {
                let expanded = PathBuf::from(crate::util::expand_tilde(&d));
                if expanded.is_absolute() {
                    expanded
                } else {
                    PathBuf::from(&self.process_cwd).join(expanded)
                }
            })
            .filter(|p| p.is_dir())
            .or_else(|| (!self.process_cwd.is_empty()).then(|| PathBuf::from(&self.process_cwd)));

        // Allocate a non-colliding host terminal id above Scheme's small ids and
        // well below `REMOTE_TERM_ID_BIT` (`1 << 62`).
        let mut id = (1u64 << 60) | (self.terminals.len() as u64 + 1);
        while self.terminals.contains_key(&id) {
            id += 1;
        }

        let mut launch = crate::terminal::TerminalLaunchConfig::from_settings(
            cx.global::<crate::settings::Settings>(),
        );
        launch.tab_group_id = tab_group_id;
        let env = crate::process::EnvOverrides::default();
        let program_spec = program.and_then(|s| {
            let mut parts = s.split_whitespace();
            let cmd = parts.next()?.to_string();
            let args: Vec<String> = parts.map(str::to_string).collect();
            Some((cmd, args))
        });
        let mut terminal = crate::terminal::Terminal::new(
            id,
            explicit_unique.clone().unwrap_or_default(),
            80,
            24,
            8,
            16,
            program_spec,
            cwd,
            &env,
            launch,
            self.term_events_tx.clone(),
        )
        .map_err(|e| format!("spawn terminal failed: {e}"))?;

        let term_name = match explicit_unique {
            Some(name) => name,
            None => {
                let desired = terminal.desired_name();
                let unique = self.unique_terminal_buffer_name(&desired, None);
                terminal.buffer_name = unique.clone();
                unique
            }
        };
        let is_dark = crate::glass::is_dark(cx.global::<crate::theme::Theme>().background());
        terminal.notify_color_scheme(is_dark);
        self.last_terminal_is_dark = Some(is_dark);
        self.terminals.insert(id, terminal);
        let doc = make_special_document(term_name.clone(), "term", "");
        let new_id = doc.id;
        self.inactive.push(doc);
        self.multiplexer_host_on_buffer_added(new_id);
        cx.notify();
        Ok((new_id, term_name))
    }

    /// Spawn a new local terminal buffer on the host without switching the host
    /// user's active buffer or pane focus, then broadcast `BufferAdded`.
    fn multiplexer_spawn_terminal_inactive(
        &mut self,
        requested_name: Option<String>,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        match self.multiplexer_create_inactive_terminal(requested_name, None, directory, None, cx) {
            Ok((_, term_name)) => {
                if !self.is_single_pane_single_local_ws() {
                    self.attach_inactive_buffer_to_new_local_tab_group(term_name, false);
                }
                self.sync_buffers();
                cx.notify();
                Vec::new()
            }
            Err(message) => vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message,
                client_op_id: None,
            }],
        }
    }

    /// Handle `ClientMsg::BufferScroll`: apply the client's vertical (and
    /// optional horizontal) scroll position to the host document and any panes
    /// displaying it.
    fn multiplexer_handle_buffer_scroll(
        &mut self,
        buf_id: BufferId,
        tab_group_id: Option<u64>,
        pane_id: Option<usize>,
        top_line: f32,
        h_scroll: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        if !self
            .multiplexer_host
            .as_ref()
            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
        {
            return;
        }
        let top_line = if top_line.is_finite() {
            top_line.max(0.0)
        } else {
            0.0
        };
        let doc_name = doc.name.clone();
        let is_hex = doc.hex.is_some();
        let is_grid = doc.grid.is_some();

        if is_hex {
            if let Some(d) = self.doc_by_id_mut(buf_id)
                && let Some(h) = d.hex.as_deref_mut()
            {
                let len = h.data.len();
                h.view.top = top_line.round() as usize;
                h.view.clamp_top(len);
            }
            cx.notify();
            return;
        }

        if is_grid {
            if let Some(d) = self.doc_by_id_mut(buf_id)
                && let Some(g) = d.grid.as_deref_mut()
            {
                g.view.scroll_y = f64::from(top_line);
                if let Some(hx) = h_scroll.filter(|v| v.is_finite()) {
                    g.view.scroll_x = f64::from(hx.max(0.0));
                }
                g.view.clamp_scroll();
            }
            cx.notify();
            return;
        }

        // Text / Special buffer: convert fractional lines into host pixels.
        let lh = f32::from(self.line_height).max(1.0);
        let desired_px = (top_line * lh).max(0.0);
        let applied_px = if self.active.id == buf_id {
            let vh = f32::from(self.viewport_height);
            let max = self.max_scroll_offset(vh);
            let clamped = if max > 0.0 || vh > 0.0 {
                desired_px.clamp(0.0, max)
            } else {
                desired_px
            };
            self.active.scroll_offset = px(clamped);
            if let Some(hx) = h_scroll.filter(|v| v.is_finite())
                && !self.word_wrap
            {
                self.h_scroll_offset = px(hx.max(0.0));
            }
            clamped
        } else {
            if let Some(d) = self.doc_by_id_mut(buf_id) {
                let line_count = d.buffer.line_count().max(1);
                let max_est = (line_count.saturating_sub(1) as f32 * lh).max(0.0);
                let clamped = desired_px.min(max_est);
                d.scroll_offset = px(clamped);
                clamped
            } else {
                desired_px
            }
        };

        // Keep matching pane scroll state in sync (both active and background tab groups).
        let active_ws_id = self.active_tab_group_id();
        let active_matches_group = tab_group_id.is_none_or(|gid| active_ws_id == Some(gid));
        let mut updated_specific = false;
        if active_matches_group
            && let Some(pid) = pane_id
            && let Some(p) = self
                .panes
                .iter_mut()
                .find(|p| p.id == pid && p.buffer == doc_name)
        {
            p.scroll = px(applied_px);
            updated_specific = true;
        }
        if !updated_specific {
            for p in &mut self.panes {
                if p.buffer == doc_name {
                    p.scroll = px(applied_px);
                }
            }
        }
        for (ws_idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if ws_idx == self.active_workspace_idx || ws.host.is_remote() {
                continue;
            }
            if tab_group_id.is_some_and(|gid| ws.id != gid) {
                continue;
            }
            for p in &mut ws.panes {
                if p.buffer == doc_name && pane_id.is_none_or(|pid| p.id == pid) {
                    p.scroll = px(applied_px);
                }
            }
        }
        cx.notify();
    }

    /// Resolve a local host workspace tab group id from an explicit
    /// `tab_group_id`, a `buf_id` currently displayed in a pane, or the active
    /// local workspace tab.
    fn multiplexer_resolve_host_tab_group(
        &self,
        tab_group_id: Option<u64>,
        buf_id: Option<BufferId>,
    ) -> Option<u64> {
        if let Some(gid) = tab_group_id
            && self
                .workspace_tabs
                .iter()
                .any(|w| w.id == gid && w.host.is_local())
        {
            return Some(gid);
        }
        if let Some(bid) = buf_id
            && let Some(doc_name) = self.doc_by_id(bid).map(|d| d.name.as_str())
        {
            if self.active_workspace_host().is_local()
                && self.panes.iter().any(|p| p.buffer == doc_name)
            {
                return self.active_tab_group_id();
            }
            for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
                if ws.host.is_remote() || ws_idx == self.active_workspace_idx {
                    continue;
                }
                if ws.panes.iter().any(|p| p.buffer == doc_name) {
                    return Some(ws.id);
                }
            }
        }
        self.preferred_local_workspace_id()
    }

    /// Run `f` while suppressing intermediate host broadcasts (such as
    /// mid-mutation `TabGroupsUpdated` frames) so multi-step tab-group changes
    /// emit a single atomic snapshot when finished.
    fn with_suppressed_host_broadcast<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            let prev = sync.suppress_host_broadcast;
            sync.suppress_host_broadcast = true;
            Some(prev)
        } else {
            None
        };
        let out = f(self);
        if let Some(prev) = prev
            && let Some(host) = &self.multiplexer_host
        {
            host.sync.lock().unwrap().suppress_host_broadcast = prev;
        }
        out
    }

    /// Synchronously evaluate a Scheme action inside the currently active
    /// workspace tab group (used inside `with_target_tab_group` so background
    /// tab-group commands apply to that tab group instead of running async
    /// later in the host user's active tab group).
    fn run_scheme_action_sync(&mut self, name: &str, arg: Option<&str>, cx: &mut Context<Self>) {
        self.publish_point();
        let (cmds, _) = match arg {
            Some(a) => self
                .script
                .eval_collecting_within(&format!("({name} {a:?})"), Duration::from_secs(3)),
            None => self.script.call_action_within(name, Duration::from_secs(3)),
        };
        for cmd in cmds {
            self.apply_command(cmd, cx);
        }
    }

    /// Handle `ClientMsg::SplitPane`: split the requested pane inside the
    /// target host workspace tab group (without stealing host focus if it is a
    /// background tab group) and broadcast updated tab groups to all clients.
    #[allow(clippy::too_many_arguments)]
    fn multiplexer_handle_split_pane(
        &mut self,
        perms: &PeerPermissions,
        tab_group_id: Option<u64>,
        pane_id: Option<usize>,
        buf_id: Option<BufferId>,
        vertical: bool,
        ratio: Option<f32>,
        action: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let res = self.with_suppressed_host_broadcast(|ed| {
            // Preserve all visible tabs when leaving single-workspace single-pane
            // mode, and ensure an unattached Primary buffer gets its own tab group
            // before resolving `target_ws_id` so splitting it does not hijack the
            // host user's active tab.
            ed.promote_single_workspace_primary_buffers_to_tab_groups(None);
            let Some(target_ws_id) = ed.multiplexer_resolve_host_tab_group(tab_group_id, buf_id)
            else {
                return Err("no host tab group available to split".to_string());
            };
            let axis = SplitAxis::from_vertical(vertical);
            let split_ratio = ratio.unwrap_or(0.5);
            let buf_name_hint = buf_id.and_then(|bid| ed.doc_by_id(bid).map(|d| d.name.clone()));
            let can_eval = perms.can_eval_commands;

            ed.with_target_tab_group(Some(target_ws_id), cx, |ed, cx| {
                let src_pane = pane_id
                    .filter(|&pid| ed.layout.contains(pid) && ed.pane(pid).is_some())
                    .or_else(|| {
                        buf_name_hint.as_deref().and_then(|name| {
                            ed.panes
                                .iter()
                                .find(|p| p.buffer == name && ed.layout.contains(p.id))
                                .map(|p| p.id)
                        })
                    })
                    .unwrap_or(ed.selected_pane);

                ed.select_pane(src_pane, cx);

                let eff_action = match action.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("default") => s.to_string(),
                    _ => {
                        let major = if ed.pane_terminal_id(src_pane).is_some() {
                            Some("term".to_string())
                        } else {
                            ed.pane_major_mode(src_pane).map(str::to_string)
                        };
                        cx.global::<crate::settings::Settings>()
                            .split_action_for(major.as_deref())
                            .to_string()
                    }
                };

                match eff_action.trim() {
                    "same" | "clone" => {
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                    }
                    "new" | "empty" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_empty_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "grid" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_grid_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "prose" | "writer" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_prose_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "scratch" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.open_scratch_buffer(cx);
                    }
                    "welcome" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        if ed.has_buffer("*welcome*") {
                            ed.switch_to_buffer_in_current_pane("*welcome*", true, cx);
                        } else {
                            ed.switch_to_doc(make_special_document(
                                "*welcome*".into(),
                                "welcome-mode",
                                "",
                            ));
                            ed.after_activation(true, cx);
                        }
                        ed.run_scheme_action_sync("welcome", None, cx);
                    }
                    "" | "term" | "terminal" | "new-terminal" => {
                        let start_dir = ed
                            .active_tab_group_terminal_directory()
                            .map(|p| p.to_string_lossy().into_owned());
                        let tab_group_id = ed.active_tab_group_id();
                        let (_, term_name) = ed.multiplexer_create_inactive_terminal(
                            None,
                            None,
                            start_dir,
                            tab_group_id,
                            cx,
                        )?;
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.switch_to_buffer_in_current_pane(&term_name, true, cx);
                    }
                    cmd if cmd.starts_with("program:") => {
                        let prog = cmd.trim_start_matches("program:").trim();
                        if prog.is_empty() {
                            return Err("program split action requires an argument".into());
                        }
                        let start_dir = ed
                            .active_tab_group_terminal_directory()
                            .map(|p| p.to_string_lossy().into_owned());
                        let tab_group_id = ed.active_tab_group_id();
                        let (_, term_name) = ed.multiplexer_create_inactive_terminal(
                            None,
                            Some(prog),
                            start_dir,
                            tab_group_id,
                            cx,
                        )?;
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.switch_to_buffer_in_current_pane(&term_name, true, cx);
                    }
                    cmd => {
                        if !can_eval {
                            return Err("command split action requires owner permissions".into());
                        }
                        let (name, arg) = match cmd.split_once('\0') {
                            Some((n, a)) => (n, Some(a)),
                            None => (cmd, None),
                        };
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.mark_pane_ephemeral(new_id);
                        ed.select_pane(new_id, cx);
                        ed.run_scheme_action_sync(name, arg, cx);
                    }
                }
                Ok(())
            })
        });

        self.sync_tab_groups();
        cx.notify();
        match res {
            Ok(()) => Vec::new(),
            Err(message) => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message,
                client_op_id: None,
            }],
        }
    }

    /// Handle `ClientMsg::ClosePane`: remove a non-sole split pane from the
    /// target host workspace tab group and broadcast updated tab groups.
    fn multiplexer_handle_close_pane(
        &mut self,
        tab_group_id: Option<u64>,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(target_ws_id) = self.multiplexer_resolve_host_tab_group(tab_group_id, None) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "no host tab group available".into(),
                client_op_id: None,
            }];
        };
        let _ = self.with_target_tab_group(Some(target_ws_id), cx, |ed, cx| {
            ed.close_pane_if_not_sole(pane_id, cx);
            Ok(())
        });
        self.sync_tab_groups();
        cx.notify();
        Vec::new()
    }

    /// Handle `ClientMsg::NewTabGroup`: create a new local workspace tab group
    /// on the host (without stealing the host user's active tab group) and
    /// broadcast `BufferAdded` + `TabGroupsUpdated`.
    fn multiplexer_handle_new_tab_group(
        &mut self,
        perms: &PeerPermissions,
        action: Option<String>,
        arg: Option<String>,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let choice = match action.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("default") => {
                s.to_ascii_lowercase()
            }
            _ => {
                let raw = cx
                    .global::<crate::settings::Settings>()
                    .startup_buffer()
                    .trim()
                    .to_ascii_lowercase();
                if raw == "welcome" {
                    "empty".to_string()
                } else {
                    raw
                }
            }
        };

        let home_or_dir = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .or_else(|| crate::runtime::home_dir().map(|p| p.to_string_lossy().into_owned()));

        let created: Result<(Option<BufferId>, String), (ErrorCode, String)> = self
            .with_suppressed_host_broadcast(|ed| {
                let res: Result<(Option<BufferId>, String), (ErrorCode, String)> = match choice
                    .as_str()
                {
                    "terminal" | "term" => ed
                        .multiplexer_create_inactive_terminal(None, None, home_or_dir, None, cx)
                        .map(|(id, name)| (Some(id), name))
                        .map_err(|e| (ErrorCode::Internal, e)),
                    "program" => {
                        let Some(prog) = arg.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        else {
                            return Err((
                                ErrorCode::InvalidRequest,
                                "program action requires an argument".into(),
                            ));
                        };
                        ed.multiplexer_create_inactive_terminal(
                            None,
                            Some(prog),
                            home_or_dir,
                            None,
                            cx,
                        )
                        .map(|(id, name)| (Some(id), name))
                        .map_err(|e| (ErrorCode::Internal, e))
                    }
                    "grid" => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "[Spreadsheet]".to_string()
                            } else {
                                format!("[Spreadsheet]<{n}>")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let wb = sheets::grid::model::Workbook::from_cells("Sheet1", Vec::new());
                        let grid_doc =
                            grid::GridDoc::new(wb, Some("csv".into()), 0, &ed.grid_ui.opts);
                        let mut doc = make_document(name.clone(), None, "");
                        doc.grid = Some(Box::new(grid_doc));
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        ed.multiplexer_host_on_buffer_added(new_id);
                        Ok((Some(new_id), name))
                    }
                    "prose" | "writer" => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "untitled.md".to_string()
                            } else {
                                format!("untitled<{n}>.md")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let mut doc = make_document(name.clone(), None, "");
                        let mut pdoc = prosebuf::ProseDoc::new(
                            "markdown".to_string(),
                            Some("markdown".to_string()),
                            crate::prose::ProseView::default(),
                        );
                        pdoc.sync("");
                        doc.prose = Some(Box::new(pdoc));
                        doc.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new(
                            "prose-mode",
                        ));
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        ed.multiplexer_host_on_buffer_added(new_id);
                        Ok((Some(new_id), name))
                    }
                    "scratch" => {
                        let new_id = if !ed.has_buffer("*scratch*") {
                            let doc = make_document("*scratch*".into(), None, "");
                            let id = doc.id;
                            ed.inactive.push(doc);
                            ed.multiplexer_host_on_buffer_added(id);
                            Some(id)
                        } else {
                            ed.doc_by_name("*scratch*").map(|d| d.id)
                        };
                        Ok((new_id, "*scratch*".to_string()))
                    }
                    "welcome" => {
                        let new_id = if !ed.has_buffer("*welcome*") {
                            let doc = make_special_document("*welcome*".into(), "welcome-mode", "");
                            let id = doc.id;
                            ed.inactive.push(doc);
                            ed.multiplexer_host_on_buffer_added(id);
                            Some(id)
                        } else {
                            ed.doc_by_name("*welcome*").map(|d| d.id)
                        };
                        Ok((new_id, "*welcome*".to_string()))
                    }
                    "command" if !perms.can_eval_commands => Err((
                        ErrorCode::Forbidden,
                        "command new-tab action requires owner permissions".into(),
                    )),
                    // "empty", "new", authorized "command", or any unrecognized default value.
                    _ => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "[No Name]".to_string()
                            } else {
                                format!("[No Name]<{n}>")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let doc = make_document(name.clone(), None, "");
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        if choice != "command" {
                            ed.multiplexer_host_on_buffer_added(new_id);
                        }
                        Ok((Some(new_id), name))
                    }
                };
                let (new_id, buf_name) = res?;

                // Preserve every previously visible tab when transitioning from
                // single-workspace single-pane mode into multi-tab-group mode.
                ed.promote_single_workspace_primary_buffers_to_tab_groups(new_id);

                let ws_id = ed.next_workspace_id;
                ed.next_workspace_id += 1;
                let mut pane0 = Pane::new(0, buf_name.clone(), 0, px(0.));
                if choice == "command" {
                    pane0.ephemeral_initial = true;
                }
                ed.workspace_tabs.push(WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![pane0],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: choice == "scratch",
                });

                if choice == "command"
                    && let Some(cmd_name) = arg.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let seed_name = buf_name.clone();
                    let _ = ed.with_target_tab_group(Some(ws_id), cx, |ed, cx| {
                        ed.run_scheme_action_sync(cmd_name, None, cx);
                        // If the command replaced the ephemeral seed buffer,
                        // drop the unused `[No Name]` seed instead of leaking it.
                        if ed.active.name != seed_name
                            && !ed.panes.iter().any(|p| p.buffer == seed_name)
                            && let Some(idx) = ed.inactive_index(&seed_name)
                        {
                            ed.inactive.remove(idx);
                        }
                        Ok(())
                    });
                } else if choice == "welcome" {
                    let _ = ed.with_target_tab_group(Some(ws_id), cx, |ed, cx| {
                        ed.run_scheme_action_sync("welcome", None, cx);
                        Ok(())
                    });
                }

                Ok((new_id, buf_name))
            });

        if let Err((code, message)) = created {
            return vec![ServerMsg::Error {
                code,
                message,
                client_op_id: None,
            }];
        }

        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Handle `ClientMsg::CloseTabGroup`: remove local workspace tab group
    /// `tab_group_id` on the host and kill buffers exclusive to it (without
    /// stealing host focus when closing a background tab group).
    fn multiplexer_handle_close_tab_group(
        &mut self,
        tab_group_id: u64,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.id == tab_group_id && w.host.is_local())
        else {
            return Vec::new();
        };

        self.with_suppressed_host_broadcast(|ed| {
            let local_indices: Vec<usize> = ed
                .workspace_tabs
                .iter()
                .enumerate()
                .filter(|(_, w)| w.host.is_local())
                .map(|(i, _)| i)
                .collect();

            let closing_buffers: Vec<String> = {
                let panes = if idx == ed.active_workspace_idx {
                    &ed.panes
                } else {
                    &ed.workspace_tabs[idx].panes
                };
                let mut names = Vec::new();
                for p in panes {
                    if !names.contains(&p.buffer) {
                        names.push(p.buffer.clone());
                    }
                }
                names
            };
            let other_buffers: HashSet<String> = ed
                .workspace_tabs
                .iter()
                .enumerate()
                .filter(|(i, w)| *i != idx && w.host.is_local())
                .flat_map(|(i, ws)| {
                    let panes = if i == ed.active_workspace_idx {
                        &ed.panes
                    } else {
                        &ws.panes
                    };
                    panes.iter().map(|p| p.buffer.clone())
                })
                .collect();
            let exclusive: Vec<String> = closing_buffers
                .into_iter()
                .filter(|b| !other_buffers.contains(b))
                .collect();

            if local_indices.len() <= 1 {
                for name in exclusive {
                    if !matches!(name.as_str(), "*scratch*" | "*Messages*") && ed.has_buffer(&name)
                    {
                        if name == ed.active.name {
                            ed.kill_active_buffer(cx);
                        } else {
                            ed.kill_buffer_named(&name, cx);
                        }
                    }
                }
                return;
            }

            if idx == ed.active_workspace_idx {
                let pos = local_indices.iter().position(|&i| i == idx).unwrap_or(0);
                let neighbor = if pos > 0 {
                    local_indices[pos - 1]
                } else {
                    local_indices[1]
                };
                ed.swap_workspace_tab_state(neighbor);
                ed.sync_active_buffer_to_selected_pane(cx);
            }
            ed.workspace_tabs.remove(idx);
            if idx < ed.active_workspace_idx {
                ed.active_workspace_idx -= 1;
            }
            for name in exclusive {
                if !matches!(name.as_str(), "*scratch*" | "*Messages*") && ed.has_buffer(&name) {
                    ed.kill_buffer_named(&name, cx);
                }
            }
        });

        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Open (or refresh) `*magit*` on the host for the git repository enclosing
    /// `directory` without stealing host focus, and send `BufferAdded` directly
    /// to the requesting client so it switches straight to `host:*magit*`.
    fn multiplexer_open_magit_inactive(
        &mut self,
        client_id: ClientId,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let target_dir = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(|d| {
                let expanded = PathBuf::from(crate::util::expand_tilde(&d));
                if expanded.is_absolute() {
                    expanded
                } else {
                    PathBuf::from(&self.process_cwd).join(expanded)
                }
            })
            .unwrap_or_else(|| PathBuf::from(&self.process_cwd));

        let repo_root = ::gix::discover(&target_dir)
            .ok()
            .and_then(|repo| repo.workdir().map(|p| p.to_string_lossy().into_owned()));
        let Some(repo_root) = repo_root else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "Not inside a git repository".into(),
                client_op_id: None,
            }];
        };

        let expr = format!("(magit-status-in {repo_root:?})");
        let mut replies = self.multiplexer_eval_and_intercept(client_id, 0, None, &expr, None, cx);
        if let Some(magit_id) = self.doc_by_name("*magit*").map(|d| d.id) {
            if !self.is_single_pane_single_local_ws() {
                self.attach_inactive_buffer_to_new_local_tab_group("*magit*".to_string(), false);
                self.sync_tab_groups();
                cx.notify();
            }
            if let Some(summary) = self.multiplexer_summary_for_id(magit_id) {
                replies.push(ServerMsg::BufferAdded { summary });
            }
        }
        replies
    }

    // ── Save any buffer by BufferId without stealing host focus ─────────────

    pub(super) fn multiplexer_uploads_dir(&self) -> PathBuf {
        self.multiplexer_host
            .as_ref()
            .and_then(|h| h.sync.lock().unwrap().uploads_dir_override.clone())
            .unwrap_or_else(|| crate::multiplexer::multiplexer_cache_dir().join("uploads"))
    }

    fn multiplexer_upload_buffer_image(
        &mut self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        if bytes.len() > crate::multiplexer::protocol::MAX_UPLOAD_BYTES {
            return Err((
                ErrorCode::PayloadTooLarge,
                format!(
                    "upload exceeds {} byte limit",
                    crate::multiplexer::protocol::MAX_UPLOAD_BYTES
                ),
            ));
        }
        if !crate::prose::image::is_supported_image_path(Path::new(filename)) {
            return Err((
                ErrorCode::InvalidRequest,
                format!("unsupported image format: {filename}"),
            ));
        }
        let doc_path = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return Err((
                    ErrorCode::BufferNotFound,
                    format!("buffer {buf_id} not found"),
                ));
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return Err((ErrorCode::Forbidden, "buffer is private".into()));
            }
            if doc.read_only {
                return Err((
                    ErrorCode::ReadOnlyOrNarrowed,
                    format!("buffer {} is read-only", doc.name),
                ));
            }
            doc.path.clone()
        };

        let resp = if let Some(path) = doc_path {
            let asset_dir = cx
                .global::<crate::settings::Settings>()
                .prose_image_dir()
                .to_string();
            let placed =
                crate::prose::image::place_image_beside_doc(&path, &asset_dir, filename, bytes)
                    .map_err(|e| (ErrorCode::Internal, e))?;
            UploadResponse {
                path: placed.abs_path.to_string_lossy().into_owned(),
                size: bytes.len(),
                sha256: placed.sha256,
                markdown_src: Some(placed.markdown_src),
                staged: false,
            }
        } else {
            let uploads_dir = self.multiplexer_uploads_dir();
            crate::multiplexer::server::stage_upload_in_dir(&uploads_dir, filename, bytes)?
        };

        // Pre-register the uploaded bytes in the host blob cache so any
        // subscribed client can immediately fetch `/v1/blobs/{sha256}`.
        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            if sync.blobs.len() >= 128 {
                sync.blobs.clear();
            }
            sync.blobs
                .entry(resp.sha256.clone())
                .or_insert_with(|| bytes.to_vec());
        }
        Ok(resp)
    }

    fn multiplexer_save_buffer_as_by_id(
        &mut self,
        buf_id: BufferId,
        raw_path: &str,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "save path cannot be empty".into(),
                client_op_id: None,
            }];
        }
        let mut target = PathBuf::from(expand_path(trimmed));
        {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            if doc.special.is_some() || doc.grid.is_some() || doc.hex.is_some() {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("buffer {} does not support save-as", doc.name),
                    client_op_id: None,
                }];
            }
            if trimmed.ends_with('/') || target.is_dir() {
                let name = doc
                    .path
                    .as_deref()
                    .and_then(Path::file_name)
                    .map_or_else(|| doc.name.clone(), |n| n.to_string_lossy().into());
                target.push(name);
            }
        }

        // Prevent overwriting a file visited by another buffer on the host.
        let target_id = super::buffers::file_identity(&target);
        let conflict = [&self.active]
            .into_iter()
            .chain(self.inactive.iter())
            .find(|d| d.id != buf_id && super::buffers::visits_identity(d, &target_id))
            .map(|d| d.name.clone());
        if let Some(other) = conflict {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("{} is already visited by {other}", target.display()),
                client_op_id: None,
            }];
        }

        // Check exclusion patterns for the new path.
        if let Some(host) = &self.multiplexer_host {
            let sync = host.sync.lock().unwrap();
            let base = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let path_str = target.to_string_lossy();
            if is_excluded_buffer(&base, Some(&path_str), &sync.exclude_patterns) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("path '{}' is excluded by host policy", target.display()),
                    client_op_id: None,
                }];
            }
        }

        let new_base = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty());
        let unique_name = new_base.map(|base| self.unique_buffer_name(&base, &target));

        let old_name = self.doc_by_id(buf_id).map(|d| d.name.clone());
        if let Some(doc) = self.doc_by_id_mut(buf_id) {
            doc.path = Some(target.clone());
        }
        if let (Some(old), Some(new)) = (old_name, unique_name)
            && old != new
        {
            let _ = self.rename_buffer_named(&old, &new, cx);
        }

        let replies = self.multiplexer_save_buffer_by_id(buf_id, cx);
        if replies.is_empty() {
            // Ensure all subscribed clients receive the updated visited path & metadata.
            self.multiplexer_host_on_doc_replaced(buf_id);
        }
        replies
    }

    fn multiplexer_save_buffer_by_id(
        &mut self,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let (path, is_prose) = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            let Some(path) = doc.path.clone() else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("buffer {} has no file path", doc.name),
                    client_op_id: None,
                }];
            };
            let is_prose = doc.prose.is_some()
                || super::multiplexer_client::is_prose_major_mode(doc.modes.major());
            (path, is_prose)
        };

        // Relocate any staged Writer images into `<doc_dir>/<prose-image-dir>/`
        // and rewrite their Markdown links before writing the buffer to disk.
        let mut relocated_any = false;
        if is_prose {
            let staged_root = self.multiplexer_uploads_dir();
            let asset_dir = cx
                .global::<crate::settings::Settings>()
                .prose_image_dir()
                .to_string();
            let current_text = self
                .doc_by_id(buf_id)
                .map(|d| d.buffer.full_text())
                .unwrap_or_default();
            let (updated, relocated) = crate::prose::image::relocate_staged_images_in_markdown(
                &current_text,
                &staged_root,
                &path,
                &asset_dir,
            );
            if !relocated.is_empty() {
                relocated_any = true;
                if let Some(doc) = self.doc_by_id_mut(buf_id) {
                    let len = doc.buffer.len();
                    doc.buffer.replace(0..len, &updated);
                    let clamped_start = doc.selected_range.start.min(doc.buffer.len());
                    let clamped_end = doc.selected_range.end.min(doc.buffer.len());
                    doc.selected_range = clamped_start..clamped_end;
                    if let Some(p) = doc.prose.as_deref_mut() {
                        p.sync(&updated);
                    }
                }
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    for r in &relocated {
                        if let Ok(bytes) = std::fs::read(&r.dest_path) {
                            sync.blobs.entry(r.sha256.clone()).or_insert(bytes);
                        }
                    }
                }
            }
        }

        let bytes = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            match doc.save_bytes() {
                Ok(b) => b,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: format!("save failed: {e}"),
                        client_op_id: None,
                    }];
                }
            }
        };
        let ticket = crate::save::ticket(&path);
        if let Err(e) = crate::save::write_sequenced(&ticket, &path, &bytes) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: format!("write {}: {e}", path.display()),
                client_op_id: None,
            }];
        }
        let saved_uri = if let Some(doc) = self.doc_by_id_mut(buf_id) {
            doc.mark_saved();
            Some(document_uri(doc))
        } else {
            None
        };
        if let Some(uri) = saved_uri {
            self.lsp_did_save(&uri);
        }
        self.rewatch_file(&path, cx);
        if relocated_any {
            self.multiplexer_host_on_doc_replaced(buf_id);
        }
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
        cx.notify();
        Vec::new()
    }

    // ── Host-side LSP diagnostics / hover fallback ──────────────────────────

    fn multiplexer_handle_lsp_request(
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
        let allowed = self
            .multiplexer_host
            .as_ref()
            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
        if !allowed {
            return RemoteLspResult::Error {
                message: "buffer is private".into(),
            };
        }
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
                let sha = crate::util::hex_encode(Sha256::digest(&bytes));
                sync.blobs.entry(sha.clone()).or_insert(bytes);
                line_images.push(WireLineImage {
                    line,
                    sha256: sha,
                    width: *width,
                });
            }
        }
        let mut prose_images = HashMap::new();
        if doc.prose.is_some() || super::multiplexer_client::is_prose_major_mode(doc.modes.major())
        {
            let text = doc.buffer.full_text();
            let parsed = crate::prose::parse::parse_markdown(&text);
            for block in parsed.blocks {
                let crate::prose::parse::ProseBlock::Image { src, .. } = block else {
                    continue;
                };
                if prose_images.contains_key(&src) {
                    continue;
                }
                let Some(resolved) =
                    crate::prose::image::resolve_image_path(doc.path.as_deref(), &src)
                else {
                    continue;
                };
                let Ok(meta) = std::fs::metadata(&resolved) else {
                    continue;
                };
                if !meta.is_file()
                    || meta.len() > crate::multiplexer::protocol::MAX_UPLOAD_BYTES as u64
                {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&resolved) {
                    let sha = crate::util::hex_encode(Sha256::digest(&bytes));
                    if sync.blobs.len() >= 128 && !sync.blobs.contains_key(&sha) {
                        sync.blobs.clear();
                    }
                    sync.blobs.entry(sha.clone()).or_insert(bytes);
                    prose_images.insert(src, sha);
                }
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
            prose_images,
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

fn build_syntax_highlights_for_doc(
    doc: &Document,
    buf_id: BufferId,
    rev: u64,
    start_byte: usize,
    end_byte: usize,
) -> ServerMsg {
    let language = doc.modes.active_language().map(str::to_string).or_else(|| {
        (doc.highlighter.is_some() && doc.modes.major() == "anvil-repl-mode")
            .then(|| "scheme".to_string())
    });
    build_syntax_highlights_from_parts(
        buf_id,
        rev,
        &doc.buffer,
        doc.highlighter.as_ref(),
        language,
        start_byte,
        end_byte,
    )
}

fn snapshot_terminal(term: &Terminal, blobs: &mut HashMap<String, Vec<u8>>) -> WireTermSnapshot {
    let snap = term.session().snapshot();
    let cwd = term.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
    let mut register = |sha: String, png: Vec<u8>| {
        blobs.entry(sha).or_insert(png);
    };
    build_wire_term_snapshot(&snap, term.title.clone(), term.exited, cwd, &mut register)
}

/// Shared formula-engine `Source` adapter for both `multiplexer_host` and `multiplexer_client`
/// (replaces duplicated `HostGridSource` / `ClientGridSource` and properly
/// implements `sheet_name()` and case-insensitive `other_sheet()`!).
pub(super) struct MultiplexerGridSource<'a> {
    pub wb: &'a sheets::grid::model::Workbook,
    pub sheet: usize,
    pub others: &'a HashMap<String, sheets::formula::engine::SheetValues>,
}

impl sheets::formula::engine::Source for MultiplexerGridSource<'_> {
    fn text(&self, row: usize, col: usize) -> &str {
        self.wb.cell(self.sheet, row, col)
    }
    fn extent(&self) -> (usize, usize) {
        (self.wb.used_rows(self.sheet), self.wb.used_cols(self.sheet))
    }
    fn sheet_name(&self) -> &str {
        &self.wb.sheet(self.sheet).name
    }
    fn other_sheet(&self, name: &str) -> Option<&sheets::formula::engine::SheetValues> {
        self.others.get(&name.to_lowercase())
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

/// Shared wire style applicator used by both `multiplexer_host` and `multiplexer_client`.
pub(super) fn apply_wire_cell_style(
    fmt: &mut sheets::grid::cellfmt::CellFmt,
    style: &WireCellStyle,
) {
    fmt.bold = style.bold;
    fmt.wrap = style.wrap;
    fmt.num = style
        .num_fmt
        .as_deref()
        .and_then(sheets::grid::cellfmt::NumCode::intern);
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
    let raw_shown = sheets::formula::engine::display_text(raw_stored);
    let display = if let Some(shown) = grid.formulas.shown(row, col) {
        shown.to_string()
    } else if let Some(val) = grid.formulas.result(row, col) {
        val.to_string()
    } else {
        raw_shown.to_string()
    };
    let raw = (display != raw_shown).then(|| raw_shown.to_string());
    let f = grid.formats.get(row, col);
    let style = (f != sheets::grid::cellfmt::CellFmt::default()).then(|| WireCellStyle {
        bold: f.bold,
        fg: f.text.and_then(|i| {
            sheets::grid::cellfmt::ARGB
                .get(i as usize)
                .map(|&c| c & 0x00FF_FFFF)
        }),
        bg: f.fill.and_then(|i| {
            sheets::grid::cellfmt::ARGB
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
    let max_r = grid
        .wb
        .used_rows(sheet)
        .min(row_end)
        .min(row_start.saturating_add(500));
    let max_c = grid
        .wb
        .used_cols(sheet)
        .min(col_end)
        .min(col_start.saturating_add(128));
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

fn search_project_files(
    root: &str,
    query: &str,
    max_hits: usize,
    exclude_patterns: &[String],
) -> Vec<SearchHit> {
    if query.is_empty() {
        return Vec::new();
    }
    let root_path = Path::new(root);
    let root_base = root_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string());
    if is_excluded_buffer(&root_base, Some(root), exclude_patterns) {
        return Vec::new();
    }
    if let Ok(canon) = std::fs::canonicalize(root_path) {
        let cstr = canon.to_string_lossy();
        let cbase = canon
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| cstr.to_string());
        if is_excluded_buffer(&cbase, Some(&cstr), exclude_patterns) {
            return Vec::new();
        }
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
        let base = entry
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        if is_excluded_buffer(&base, Some(&path_str), exclude_patterns) {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(entry.path()) {
            let cstr = canon.to_string_lossy();
            let cbase = canon
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cstr.to_string());
            if is_excluded_buffer(&cbase, Some(&cstr), exclude_patterns) {
                continue;
            }
        }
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
    use crate::multiplexer::transport::local_https::{LocalHttpsTransport, client_tls_config};

    fn connect_ws(
        addr: std::net::SocketAddr,
        fp: &str,
        token: &str,
    ) -> ::net::ws::WebSocket<StreamOwned<rustls::ClientConnection, TcpStream>> {
        let cfg = client_tls_config(Some(fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let auth = format!("Bearer {token}");
        let mut ws = ::net::ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", auth.as_str())],
            tls,
            None,
        )
        .unwrap();
        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "test-client".into(),
                capabilities: vec![],
            })
            .unwrap(),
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
            // Open a secret buffer that MUST be excluded from multiplexer.
            e.switch_to_doc(make_document("*authinfo*".into(), None, "secret-pass"));
            // Open a text buffer, a grid buffer, a hex buffer, and finally focus another buffer.
            let text_doc = make_document("notes.txt".into(), None, "hello world");
            let text_id = text_doc.id;
            e.switch_to_doc(text_doc);

            let wb = sheets::grid::model::Workbook::from_cells(
                "Sheet1",
                vec![
                    (0, 0, "10".into()),
                    (1, 0, "20".into()),
                    (2, 0, sheets::formula::engine::store_formula("=SUM(A1:A2)")),
                ],
            );
            let mut gdoc = make_document("sheet.csv".into(), None, "");
            let mut gd = grid::GridDoc::new(wb, Some("csv".into()), 0, &e.grid_ui.opts);
            gd.had_formulas = true;
            let src = MultiplexerGridSource {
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

            e.start_multiplexer_host(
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
            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::ListBuffers).unwrap(),
            ))
            .unwrap();
            let bl: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            let ServerMsg::BufferList { buffers, .. } = bl else {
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
            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: text_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap(),
            ))
            .unwrap();
            let snap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(
                snap,
                ServerMsg::TextSnapshot { ref text, .. } if text == "hello world"
            ));

            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::TextEdit {
                    buf_id: text_id,
                    base_rev: 0,
                    client_op_id: 1,
                    edits: vec![ByteEdit::new(11, 11, "!")],
                })
                .unwrap(),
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
            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: grid_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap(),
            ))
            .unwrap();
            let gsnap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(gsnap, ServerMsg::GridSnapshot { .. }));

            ws.send(::net::ws::Message::Text(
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
                .unwrap(),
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
            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::Subscribe {
                    buf_id: hex_id,
                    last_seen_rev: None,
                    viewport: None,
                })
                .unwrap(),
            ))
            .unwrap();
            let hsnap: ServerMsg =
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert!(matches!(hsnap, ServerMsg::HexSnapshot { byte_len: 4, .. }));

            ws.send(::net::ws::Message::Text(
                serde_json::to_string(&ClientMsg::HexEdit {
                    buf_id: hex_id,
                    base_rev: 0,
                    client_op_id: 3,
                    op: HexMutation::Overwrite {
                        offset: 0,
                        bytes_b64: B64.encode([0xCA]),
                    },
                })
                .unwrap(),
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

            let _ = ws.close();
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
            e.stop_multiplexer_host("test done", cx);
        });
    }

    #[gpui::test]
    fn host_intercepts_remote_transient_switches_sticky_and_helm_choice(cx: &mut TestAppContext) {
        test_context(cx);
        let editor = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        let special_id = editor.update(cx, |e, cx| {
            // Register a self-contained test special mode synchronously so keymaps
            // and Scheme definitions are installed before the client connects.
            let (setup_cmds, setup_err) = e.script.eval_collecting(
                r#"
                (define *multiplexer-test-amend* #f)
                (define *multiplexer-test-steps* 0)
                (define *multiplexer-test-picked* "")

                (define (multiplexer-test-menu)
                  (transient "Test Menu"
                    (list
                      (list "Switches"
                            (list "a"
                                  (if *multiplexer-test-amend* "[x] Amend" "[ ] Amend")
                                  'multiplexer-test-toggle-amend))
                      (list "Actions"
                            (list "shift-p" "Pick" 'multiplexer-test-pick-helm)
                            (list "x" "Run" 'multiplexer-test-run)))))

                (define (multiplexer-test-toggle-amend)
                  (set! *multiplexer-test-amend* (not *multiplexer-test-amend*))
                  (multiplexer-test-menu))

                (define (multiplexer-test-pick-helm)
                  (helm (list (list "Pick target" (list "alpha" "beta") 'multiplexer-test-on-pick))))

                (define (multiplexer-test-on-pick choice)
                  (set! *multiplexer-test-picked* choice))

                (define (multiplexer-test-run)
                  (set! *multiplexer-test-picked* "ran"))

                (define (multiplexer-test-sticky)
                  (transient-sticky "Debug"
                    (list
                      (list "n" "Next" 'multiplexer-test-step)
                      (list "q" "Quit" 'multiplexer-test-quit))))

                (define (multiplexer-test-step)
                  (set! *multiplexer-test-steps* (+ *multiplexer-test-steps* 1)))

                (define (multiplexer-test-quit)
                  (transient-quit))

                (define-key "multiplexer-test-special" "?" 'multiplexer-test-menu)
                (define-key "multiplexer-test-special" "d" 'multiplexer-test-sticky)
                "#,
            );
            assert!(setup_err.is_none(), "setup eval error: {setup_err:?}");
            for cmd in setup_cmds {
                e.apply_command(cmd, cx);
            }

            let mut sdoc = make_document("*test-special*".into(), None, "special content");
            sdoc.special = Some("multiplexer-test-special".into());
            sdoc.read_only = true;
            let special_id = sdoc.id;
            e.switch_to_doc(sdoc);

            // Switch host active buffer elsewhere AND open a host-local transient so we
            // verify remote actions never clobber the host user's open transient UI!
            e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));
            e.open_transient(
                "Host Local".into(),
                vec![crate::script::TransientColumn {
                    title: None,
                    rows: vec![crate::script::TransientItem {
                        key: "h".into(),
                        label: "Local".into(),
                        command: "noop".into(),
                    }],
                }],
                false,
                cx,
            );

            // Use ReadWrite (non-Owner!) permissions to prove normal edit peers can use
            // host-offered transients & Helm choices while forged commands are rejected.
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-rw".into(),
                    level: AccessLevel::ReadWrite,
                },
                "workstation".into(),
                cx,
            );
            special_id
        });

        let fp_c = fp.clone();
        let client_thread = std::thread::spawn(move || {
            let cfg = client_tls_config(Some(&fp_c)).unwrap();
            let sock = TcpStream::connect(addr).unwrap();
            let conn =
                rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap())
                    .unwrap();
            let tls = StreamOwned::new(conn, sock);
            let mut ws = ::net::ws::client_with_config(
                &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
                &[("Authorization", "Bearer t-rw")],
                tls,
                None,
            )
            .unwrap();
            let send = |ws: &mut ::net::ws::WebSocket<
                StreamOwned<rustls::ClientConnection, TcpStream>,
            >,
                        msg: &ClientMsg| {
                ws.send(::net::ws::Message::Text(
                    serde_json::to_string(msg).unwrap(),
                ))
                .unwrap();
            };
            let recv = |ws: &mut ::net::ws::WebSocket<
                StreamOwned<rustls::ClientConnection, TcpStream>,
            >|
             -> ServerMsg {
                serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
            };

            send(
                &mut ws,
                &ClientMsg::Hello {
                    protocol_min: 1,
                    protocol_max: 1,
                    client_name: "ios-test".into(),
                    capabilities: vec![],
                },
            );
            let ServerMsg::Welcome { capabilities, .. } = recv(&mut ws) else {
                panic!("expected Welcome");
            };
            assert!(
                capabilities.iter().any(|c| c == "transients"),
                "expected 'transients' capability, got {capabilities:?}"
            );

            // 1. Press `?` on inactive special buffer -> TransientOpen with switch + key_display.
            send(
                &mut ws,
                &ClientMsg::SpecialAction {
                    buf_id: special_id,
                    action: SpecialInput::Key { chord: "?".into() },
                    point: 0,
                },
            );
            let ServerMsg::TransientOpen {
                transient_id: tid1,
                buf_id,
                title,
                sticky,
                columns,
            } = recv(&mut ws)
            else {
                panic!("expected TransientOpen");
            };
            assert_eq!(buf_id, special_id);
            assert_eq!(title, "Test Menu");
            assert!(!sticky);
            assert_eq!(columns.len(), 2);
            assert_eq!(columns[0].rows[0].switch_state, Some(false));
            assert_eq!(columns[1].rows[0].key, "shift-p");
            assert_eq!(columns[1].rows[0].key_display.as_deref(), Some("P"));

            // 2. Forged command NOT in transient allowlist -> ErrorCode::Forbidden!
            send(
                &mut ws,
                &ClientMsg::TransientInvoke {
                    transient_id: tid1,
                    buf_id: special_id,
                    command: "shell-command".into(),
                    point: 0,
                },
            );
            assert!(matches!(
                recv(&mut ws),
                ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }
            ));

            // 3. Toggle switch row -> receives refreshed TransientOpen with switch_state: Some(true).
            send(
                &mut ws,
                &ClientMsg::TransientInvoke {
                    transient_id: tid1,
                    buf_id: special_id,
                    command: "multiplexer-test-toggle-amend".into(),
                    point: 0,
                },
            );
            let ServerMsg::TransientOpen {
                transient_id: tid2,
                columns: cols2,
                ..
            } = recv(&mut ws)
            else {
                panic!("expected refreshed TransientOpen");
            };
            assert_ne!(tid2, tid1);
            assert_eq!(cols2[0].rows[0].switch_state, Some(true));
            assert_eq!(cols2[0].rows[0].label, "[x] Amend");

            // 4. Invoke Helm-choice row -> TransientClose + PromptRequest { Choice, candidates }.
            send(
                &mut ws,
                &ClientMsg::TransientInvoke {
                    transient_id: tid2,
                    buf_id: special_id,
                    command: "multiplexer-test-pick-helm".into(),
                    point: 0,
                },
            );
            assert_eq!(
                recv(&mut ws),
                ServerMsg::TransientClose { transient_id: tid2 }
            );
            let ServerMsg::PromptRequest {
                prompt_id,
                kind,
                prompt,
                candidates,
                ..
            } = recv(&mut ws)
            else {
                panic!("expected PromptRequest for Helm choice");
            };
            assert_eq!(kind, PromptKind::Choice);
            assert_eq!(prompt, "Pick target: ");
            assert_eq!(candidates, vec!["alpha", "beta"]);

            // 5. Answer Helm choice prompt with "beta".
            send(
                &mut ws,
                &ClientMsg::PromptResponse {
                    prompt_id,
                    answer: Some("beta".into()),
                },
            );

            // 6. Open sticky transient (`d`), step twice on same transient_id, then quit.
            send(
                &mut ws,
                &ClientMsg::SpecialAction {
                    buf_id: special_id,
                    action: SpecialInput::Key { chord: "d".into() },
                    point: 0,
                },
            );
            let ServerMsg::TransientOpen {
                transient_id: sticky_id,
                title: sticky_title,
                sticky: is_sticky,
                ..
            } = recv(&mut ws)
            else {
                panic!("expected sticky TransientOpen");
            };
            assert_eq!(sticky_title, "Debug");
            assert!(is_sticky);

            for seq in 1..=2 {
                send(
                    &mut ws,
                    &ClientMsg::TransientInvoke {
                        transient_id: sticky_id,
                        buf_id: special_id,
                        command: "multiplexer-test-step".into(),
                        point: 0,
                    },
                );
                // Ping confirms the sticky invoke finished without closing.
                send(&mut ws, &ClientMsg::Ping { seq });
                assert_eq!(recv(&mut ws), ServerMsg::Pong { seq });
            }

            // Quit row calls (transient-quit) -> TransientClose.
            send(
                &mut ws,
                &ClientMsg::TransientInvoke {
                    transient_id: sticky_id,
                    buf_id: special_id,
                    command: "multiplexer-test-quit".into(),
                    point: 0,
                },
            );
            assert_eq!(
                recv(&mut ws),
                ServerMsg::TransientClose {
                    transient_id: sticky_id
                }
            );

            let _ = ws.close();
        });

        while !client_thread.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        client_thread.join().unwrap();

        editor.update(cx, |e, cx| {
            // Host active buffer AND host-local transient were never disturbed!
            assert_eq!(e.active.name, "host.rs");
            assert_eq!(
                e.transient_view().map(|v| v.title),
                Some("Host Local".to_string())
            );
            // Verify Scheme state mutated by remote Helm choice & sticky steps!
            let picked = e.script.eval("*multiplexer-test-picked*").unwrap().value;
            assert_eq!(picked.as_deref(), Some("\"beta\""));
            let steps = e.script.eval("*multiplexer-test-steps*").unwrap().value;
            assert_eq!(steps.as_deref(), Some("2"));
            e.stop_multiplexer_host("test done", cx);
        });
    }

    #[gpui::test]
    fn client_handles_remote_transient_and_choice_prompt(cx: &mut TestAppContext) {
        test_context(cx);
        let editor = cx.new(Editor::new);

        editor.update(cx, |e, cx| {
            // 1. Remote TransientOpen renders locally and tracks remote ownership.
            e.handle_remote_server_msg(
                "box",
                ServerMsg::TransientOpen {
                    transient_id: 9,
                    buf_id: 4,
                    title: "Magit".into(),
                    sticky: false,
                    columns: vec![WireTransientColumn {
                        title: Some("Changes".into()),
                        rows: vec![WireTransientRow {
                            key: "c".into(),
                            key_display: None,
                            label: "Commit".into(),
                            command: "magit-commit-popup".into(),
                            switch_state: None,
                        }],
                    }],
                },
                cx,
            );
            let tv = e.transient_view().expect("transient should be open");
            assert_eq!(tv.title, "Magit");
            assert_eq!(tv.columns.len(), 1);
            assert_eq!(tv.columns[0].rows[0].command, "magit-commit-popup");
            assert_eq!(
                e.multiplexer_clients.active_remote_transient,
                Some(("box".into(), 9, 4))
            );

            // 2. Remote TransientClose closes local transient and clears state.
            e.handle_remote_server_msg("box", ServerMsg::TransientClose { transient_id: 9 }, cx);
            assert!(e.transient_view().is_none());
            assert!(e.multiplexer_clients.active_remote_transient.is_none());

            // 3. Remote PromptRequest { Choice, candidates } opens Helm locally.
            e.handle_remote_server_msg(
                "box",
                ServerMsg::PromptRequest {
                    prompt_id: 12,
                    buf_id: 4,
                    kind: PromptKind::Choice,
                    prompt: "Checkout: ".into(),
                    initial: None,
                    candidates: vec!["main".into(), "feat/ios".into()],
                },
                cx,
            );
            assert_eq!(e.helm_match_count(), 2);
            assert_eq!(
                e.multiplexer_clients.active_remote_prompt,
                Some(("box".into(), 12))
            );

            // Aborting Helm clears remote prompt tracking cleanly.
            e.helm_abort(cx);
            assert_eq!(e.helm_match_count(), 0);
            assert!(e.multiplexer_clients.active_remote_prompt.is_none());
        });
    }

    #[gpui::test]
    fn remote_terminal_drop_uploads_and_pastes_via_multiplexer(cx: &mut TestAppContext) {
        use crate::multiplexer::protocol::UploadResponse;
        use crate::multiplexer::random_hex;
        use crate::multiplexer::server::{MultiplexerBackend, MultiplexerHub, stage_upload_in_dir};

        struct TermUploadTestBackend {
            uploads_dir: std::path::PathBuf,
            pastes: Arc<Mutex<Vec<(BufferId, String)>>>,
        }

        impl MultiplexerBackend for TermUploadTestBackend {
            fn session_id(&self) -> String {
                "term-drop-sess".into()
            }
            fn host_name(&self) -> String {
                "box".into()
            }
            fn cwd(&self) -> String {
                "/work".into()
            }
            fn list_buffers(&self) -> Vec<BufferSummary> {
                vec![BufferSummary {
                    buf_id: 7,
                    name: "*terminal*".into(),
                    kind: BufferKind::Terminal,
                    path: None,
                    major_mode: "terminal".into(),
                    modified: false,
                    read_only: false,
                    rev: 0,
                    special_mode: None,
                    size_hint: 0,
                    command_running: false,
                    has_unread: false,
                }]
            }
            fn subscribe(
                &self,
                _client_id: ClientId,
                buf_id: BufferId,
                _last_seen_rev: Option<u64>,
                _viewport: Option<ViewportHint>,
            ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
                if buf_id != 7 {
                    return Err((ErrorCode::BufferNotFound, "missing".into()));
                }
                Ok(vec![ServerMsg::TermSnapshot {
                    buf_id: 7,
                    rev: 0,
                    snapshot: WireTermSnapshot {
                        cols: 80,
                        rows: 24,
                        cursor_col: 0,
                        cursor_row: 0,
                        cursor_visible: true,
                        title: "agy".into(),
                        exited: false,
                        lines: vec![],
                        ..Default::default()
                    },
                }])
            }
            fn read_buffer_bytes(
                &self,
                _buf_id: BufferId,
                _offset: usize,
                _len: usize,
            ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
                Err((ErrorCode::BufferNotFound, "not binary".into()))
            }
            fn read_blob(&self, _sha256: &str) -> Option<Vec<u8>> {
                None
            }
            fn stage_upload(
                &self,
                filename: &str,
                bytes: &[u8],
            ) -> Result<UploadResponse, (ErrorCode, String)> {
                stage_upload_in_dir(&self.uploads_dir, filename, bytes)
            }
            fn handle_client_msg(
                &self,
                _client_id: ClientId,
                _perms: &PeerPermissions,
                msg: ClientMsg,
            ) -> Vec<ServerMsg> {
                if let ClientMsg::TermPaste { buf_id, text } = msg {
                    self.pastes.lock().unwrap().push((buf_id, text));
                }
                vec![]
            }
            fn handle_term_input(
                &self,
                _client_id: ClientId,
                _perms: &PeerPermissions,
                _buf_id: BufferId,
                _bytes: &[u8],
            ) {
            }
            fn on_client_disconnected(&self, _client_id: ClientId) {}
            fn log(&self, _line: String) {}
        }

        test_context(cx);
        let tmp = std::env::temp_dir().join(format!(
            "macros-e2e-term-drop-{}-{}",
            std::process::id(),
            random_hex(6).unwrap()
        ));
        let uploads_dir = tmp.join("server-uploads");
        let local_dir = tmp.join("local-dir");
        std::fs::create_dir_all(&local_dir).unwrap();
        let local_file = tmp.join("my shot.png");
        let file_bytes = b"\x89PNG\r\n\x1a\ndropped-from-client";
        std::fs::write(&local_file, file_bytes).unwrap();

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let pastes = Arc::new(Mutex::new(Vec::new()));
        let hub = Arc::new(MultiplexerHub::new());
        let server = MultiplexerServer::start(
            transport,
            AuthPolicy::Token {
                token: "drop-tok".into(),
                level: AccessLevel::Owner,
            },
            Arc::new(TermUploadTestBackend {
                uploads_dir: uploads_dir.clone(),
                pastes: pastes.clone(),
            }),
            hub,
        );

        let editor = cx.new(Editor::new);
        editor.update(cx, |e, cx| {
            e.multiplexer_connect(
                "box".into(),
                format!("https://127.0.0.1:{}", addr.port()),
                Some("drop-tok".into()),
                Some(fp.clone()),
                false,
                cx,
            );
        });

        // Wait until client connects and receives BufferList with `*terminal*`.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut ready = false;
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            ready = editor.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("box")
                    .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ready, "client did not connect to test multiplexer server");

        // Open the remote terminal buffer and wait for its TermSnapshot.
        editor.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("box", "*terminal*", cx);
        });
        let mut remote_tid = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            remote_tid = editor.read_with(cx, |e, _| e.active_running_terminal_id());
            if remote_tid.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let tid = remote_tid.expect("remote terminal should be active and running");

        // 1. Dropping a folder into the remote terminal does NOT open local dired.
        editor.update(cx, |e, cx| {
            assert!(e.terminal_drop_files(tid, std::slice::from_ref(&local_dir), cx));
            assert_eq!(e.active.name, "box:*terminal*");
        });

        // 2. Dropping a local file uploads it to the host and sends TermPaste with the host path.
        editor.update(cx, |e, cx| {
            assert!(e.terminal_drop_files(tid, std::slice::from_ref(&local_file), cx));
            assert_eq!(e.active.name, "box:*terminal*");
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            received = pastes.lock().unwrap().clone();
            if !received.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(received.len(), 1, "expected one TermPaste after upload");
        assert_eq!(received[0].0, 7);

        let pasted_text = &received[0].1;
        #[cfg(not(windows))]
        let unescaped = pasted_text.replace(r"\ ", " ");
        #[cfg(windows)]
        let unescaped = pasted_text.trim_matches('"').to_string();
        let staged = std::path::PathBuf::from(&unescaped);
        let canon_uploads = std::fs::canonicalize(&uploads_dir).unwrap();
        assert!(
            staged.starts_with(&canon_uploads),
            "expected staged path under {}, got {pasted_text}",
            canon_uploads.display()
        );
        assert_eq!(
            staged.file_name().and_then(|n| n.to_str()),
            Some("my shot.png")
        );
        assert_eq!(std::fs::read(&staged).unwrap(), file_bytes);

        // Active buffer stayed on the remote terminal (did not open local file buffer).
        editor.update(cx, |e, cx| {
            assert_eq!(e.active.name, "box:*terminal*");
            e.multiplexer_disconnect("box", cx);
        });
        server.stop("test done");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn remote_terminal_parity_features_end_to_end(cx: &mut TestAppContext) {
        use crate::multiplexer::protocol::{
            UploadResponse, WireTermLinkTarget, WireTermModes, WireTermPromptMark,
            WireTermSearchMatch,
        };
        use crate::multiplexer::random_hex;
        use crate::multiplexer::server::{MultiplexerBackend, MultiplexerHub, stage_upload_in_dir};

        type RawInputsLog = Arc<Mutex<Vec<(BufferId, Vec<u8>)>>>;
        type MouseEventsLog = Arc<Mutex<Vec<(BufferId, u8, u8, usize, usize, u8)>>>;

        struct ParityBackend {
            hub: Arc<MultiplexerHub>,
            uploads_dir: std::path::PathBuf,
            pastes: Arc<Mutex<Vec<(BufferId, String)>>>,
            raw_inputs: RawInputsLog,
            mice: MouseEventsLog,
            focuses: Arc<Mutex<Vec<(BufferId, bool)>>>,
            spawned: Arc<Mutex<Vec<String>>>,
        }

        impl MultiplexerBackend for ParityBackend {
            fn session_id(&self) -> String {
                "parity-sess".into()
            }
            fn host_name(&self) -> String {
                "box".into()
            }
            fn cwd(&self) -> String {
                "/work".into()
            }
            fn list_buffers(&self) -> Vec<BufferSummary> {
                vec![BufferSummary {
                    buf_id: 7,
                    name: "*terminal*".into(),
                    kind: BufferKind::Terminal,
                    path: None,
                    major_mode: "term-mode".into(),
                    modified: false,
                    read_only: false,
                    rev: 0,
                    special_mode: None,
                    size_hint: 0,
                    command_running: false,
                    has_unread: false,
                }]
            }
            fn subscribe(
                &self,
                _client_id: ClientId,
                buf_id: BufferId,
                _last_seen_rev: Option<u64>,
                _viewport: Option<ViewportHint>,
            ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
                if buf_id == 7 {
                    return Ok(vec![ServerMsg::TermSnapshot {
                        buf_id: 7,
                        rev: 0,
                        snapshot: WireTermSnapshot {
                            cols: 80,
                            rows: 24,
                            cursor_col: 5,
                            cursor_row: 0,
                            cursor_visible: true,
                            cursor_shape: 2, // Bar
                            title: "agy".into(),
                            exited: false,
                            lines: vec![WireTermRow {
                                row: 0,
                                runs: vec![crate::multiplexer::protocol::WireTermRun {
                                    text: "hello world".into(),
                                    fg_ansi: Some(1),
                                    flags: 1 | 32,      // bold + strikethrough
                                    underline_style: 3, // curly
                                    has_hyperlink: true,
                                    ..Default::default()
                                }],
                            }],
                            modes: WireTermModes {
                                application_cursor_keys: true,
                                bracketed_paste: true,
                                focus_events: true,
                                mouse_tracking: 2, // Normal
                                mouse_encoding: 1, // SGR
                                kitty_keyboard_flags: rustty::KittyKeyboardFlags::DISAMBIGUATE
                                    .bits(),
                                ..Default::default()
                            },
                            cwd: Some("/work/sub".into()),
                            scrollback_count: 25,
                            prompt_marks: vec![(0, WireTermPromptMark::Success)],
                            images: vec![],
                        },
                    }]);
                }
                if buf_id == 8 {
                    return Ok(vec![ServerMsg::TermSnapshot {
                        buf_id: 8,
                        rev: 0,
                        snapshot: WireTermSnapshot {
                            cols: 80,
                            rows: 24,
                            cursor_visible: true,
                            title: "shell-2".into(),
                            ..Default::default()
                        },
                    }]);
                }
                Err((ErrorCode::BufferNotFound, "missing".into()))
            }
            fn read_buffer_bytes(
                &self,
                _buf_id: BufferId,
                _offset: usize,
                _len: usize,
            ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
                Err((ErrorCode::BufferNotFound, "not binary".into()))
            }
            fn read_blob(&self, _sha256: &str) -> Option<Vec<u8>> {
                None
            }
            fn stage_upload(
                &self,
                filename: &str,
                bytes: &[u8],
            ) -> Result<UploadResponse, (ErrorCode, String)> {
                stage_upload_in_dir(&self.uploads_dir, filename, bytes)
            }
            fn handle_client_msg(
                &self,
                _client_id: ClientId,
                _perms: &PeerPermissions,
                msg: ClientMsg,
            ) -> Vec<ServerMsg> {
                match msg {
                    ClientMsg::TermPaste { buf_id, text } => {
                        self.pastes.lock().unwrap().push((buf_id, text));
                        vec![]
                    }
                    ClientMsg::TermMouse {
                        buf_id,
                        button,
                        kind,
                        col,
                        row,
                        modifiers,
                    } => {
                        self.mice
                            .lock()
                            .unwrap()
                            .push((buf_id, button, kind, col, row, modifiers));
                        vec![]
                    }
                    ClientMsg::TermFocus { buf_id, focused } => {
                        self.focuses.lock().unwrap().push((buf_id, focused));
                        vec![]
                    }
                    ClientMsg::TermScroll {
                        buf_id,
                        req_id,
                        display_offset,
                    } => vec![ServerMsg::TermScrollbackPage {
                        buf_id,
                        req_id,
                        display_offset,
                        scrollback_count: 25,
                        lines: vec![WireTermRow {
                            row: 0,
                            runs: vec![crate::multiplexer::protocol::WireTermRun {
                                text: "OLDER SCROLLBACK LINE".into(),
                                ..Default::default()
                            }],
                        }],
                        prompt_marks: vec![(0, WireTermPromptMark::Prompt)],
                    }],
                    ClientMsg::TermSearch {
                        buf_id,
                        req_id,
                        query,
                        ..
                    } => vec![ServerMsg::TermSearchResults {
                        buf_id,
                        req_id,
                        scrollback_count: 25,
                        matches: if query == "OLDER" {
                            vec![WireTermSearchMatch {
                                line: 10,
                                start_col: 0,
                                length: 5,
                            }]
                        } else {
                            vec![]
                        },
                    }],
                    ClientMsg::TermPromptNav {
                        buf_id,
                        req_id,
                        direction,
                        ..
                    } => {
                        if direction == 0 {
                            vec![ServerMsg::TermPromptNavResult {
                                buf_id,
                                req_id,
                                display_offset: None,
                                output: Some("line1\nline2".into()),
                                message: None,
                            }]
                        } else {
                            vec![ServerMsg::TermPromptNavResult {
                                buf_id,
                                req_id,
                                display_offset: Some(12),
                                output: None,
                                message: None,
                            }]
                        }
                    }
                    ClientMsg::TermResolveLink {
                        buf_id,
                        req_id,
                        row,
                        ..
                    } => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: 0,
                        end_col: 10,
                        target: Some(WireTermLinkTarget::Url {
                            url: "https://example.com".into(),
                        }),
                    }],
                    ClientMsg::SpawnTerminal { directory, .. } => {
                        self.spawned
                            .lock()
                            .unwrap()
                            .push(directory.unwrap_or_default());
                        let summary = BufferSummary {
                            buf_id: 8,
                            name: "*terminal-2*".into(),
                            kind: BufferKind::Terminal,
                            path: None,
                            major_mode: "term-mode".into(),
                            modified: false,
                            read_only: false,
                            rev: 0,
                            special_mode: None,
                            size_hint: 0,
                            command_running: false,
                            has_unread: false,
                        };
                        self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                        vec![]
                    }
                    _ => vec![],
                }
            }
            fn handle_term_input(
                &self,
                _client_id: ClientId,
                _perms: &PeerPermissions,
                buf_id: BufferId,
                bytes: &[u8],
            ) {
                self.raw_inputs
                    .lock()
                    .unwrap()
                    .push((buf_id, bytes.to_vec()));
            }
            fn on_client_disconnected(&self, _client_id: ClientId) {}
            fn log(&self, _line: String) {}
        }

        test_context(cx);
        let tmp = std::env::temp_dir().join(format!(
            "macros-e2e-term-parity-{}-{}",
            std::process::id(),
            random_hex(6).unwrap()
        ));
        let uploads_dir = tmp.join("uploads");
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let pastes = Arc::new(Mutex::new(Vec::new()));
        let raw_inputs = Arc::new(Mutex::new(Vec::new()));
        let mice = Arc::new(Mutex::new(Vec::new()));
        let focuses = Arc::new(Mutex::new(Vec::new()));
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let hub = Arc::new(MultiplexerHub::new());
        let server = MultiplexerServer::start(
            transport,
            AuthPolicy::Token {
                token: "parity-tok".into(),
                level: AccessLevel::Owner,
            },
            Arc::new(ParityBackend {
                hub: hub.clone(),
                uploads_dir: uploads_dir.clone(),
                pastes: pastes.clone(),
                raw_inputs: raw_inputs.clone(),
                mice: mice.clone(),
                focuses: focuses.clone(),
                spawned: spawned.clone(),
            }),
            hub.clone(),
        );

        let editor = cx.new(Editor::new);
        editor.update(cx, |e, cx| {
            e.blink.window_active = true;
            e.multiplexer_connect(
                "box".into(),
                format!("https://127.0.0.1:{}", addr.port()),
                Some("parity-tok".into()),
                Some(fp.clone()),
                false,
                cx,
            );
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if editor.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("box")
                    .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        editor.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("box", "*terminal*", cx);
        });
        let mut tid = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            tid = editor.read_with(cx, |e, _| {
                e.active_running_terminal_id().filter(|id| {
                    e.multiplexer_clients
                        .remote_terminals
                        .get(id)
                        .is_some_and(|rt| rt.snapshot.scrollback_count == 25)
                })
            });
            if tid.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let tid = tid.expect("remote terminal snapshot should arrive");

        // #8 Rich styling & client ANSI palette theming + cursor shape + #10 OSC 7 CWD.
        editor.read_with(cx, |e, _| {
            let mut ansi = [0u32; 16];
            ansi[1] = 0xaa0000;
            ansi[9] = 0xff1111;
            let snap = e
                .terminal_snapshot(tid, 0xeeeeee, 0x111111, &ansi, true)
                .unwrap();
            assert_eq!(
                snap.cursor.unwrap().shape,
                crate::terminal::TermCursorShape::Bar
            );
            assert_eq!(snap.scrollback_count, 25);
            assert_eq!(
                snap.prompt_marks[0],
                Some(crate::terminal::TermPromptMark::Success)
            );
            assert_eq!(snap.cells[0].fg, 0xff1111); // bold_is_bright promoted ansi[1] -> ansi[9]
            assert_eq!(
                snap.cells[0].underline_style,
                crate::terminal::TermUnderline::Curly
            );
            assert!(snap.cells[0].strikethrough);
            assert!(snap.cells[0].has_hyperlink);
            let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
            assert_eq!(rt.snapshot.cwd.as_deref(), Some("/work/sub"));
        });

        // #3 Remote terminal selection & copy.
        editor.update(cx, |e, cx| {
            let rt = e
                .multiplexer_clients
                .remote_terminals
                .get_mut(&tid)
                .unwrap();
            rt.selection_start(0, 0, crate::terminal::Side::Left);
            rt.selection_update(0, 4, crate::terminal::Side::Right);
            assert!(e.terminal_copy(cx));
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                Some("hello")
            );
        });

        // #2 Keyboard mode sync: DECCKM Up -> ESC O A, Kitty Shift+Enter -> CSI 13;2u.
        editor.update(cx, |e, cx| {
            e.terminal_send_key(
                tid,
                &rustty::KeyEvent::new(rustty::TerminalKey::Up, rustty::KeyModifiers::EMPTY),
                cx,
            );
            e.terminal_send_key(
                tid,
                &rustty::KeyEvent::new(rustty::TerminalKey::Enter, rustty::KeyModifiers::SHIFT),
                cx,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if raw_inputs.lock().unwrap().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        {
            let got = raw_inputs.lock().unwrap();
            assert_eq!(got[0].1, b"\x1bOA");
            assert_eq!(got[1].1, b"\x1b[13;2u");
        }

        // #6 Mouse & focus forwarding.
        editor.update(cx, |e, _| {
            assert!(e.multiplexer_client_send_term_mouse(
                tid,
                rustty::MouseButton::Left,
                rustty::MouseEventKind::Press,
                3,
                2,
                rustty::KeyModifiers::EMPTY,
            ));
            e.last_focused_terminal = None;
            e.sync_terminal_focus();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if !mice.lock().unwrap().is_empty() && !focuses.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(mice.lock().unwrap()[0], (7, 0, 0, 3, 2, 0));
        assert_eq!(focuses.lock().unwrap()[0], (7, true));

        // #4 Remote scrollback & #10 OSC 133 copy output & #7 Remote link resolve.
        editor.update(cx, |e, cx| {
            e.terminal_scroll(tid, 5, cx);
            e.terminal_copy_last_output(cx);
            assert!(e.multiplexer_client_resolve_term_link(tid, 0, 2, false));
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let done = editor.read_with(cx, |e, _| {
                let scrolled = e
                    .multiplexer_clients
                    .remote_terminals
                    .get(&tid)
                    .is_some_and(|rt| rt.scrolled_lines.is_some());
                let hovered = e.terminal_hover.is_some();
                scrolled && hovered
            });
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        editor.read_with(cx, |e, cx| {
            let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
            assert_eq!(rt.display_offset, 5);
            assert_eq!(rt.active_lines()[0].runs[0].text, "OLDER SCROLLBACK LINE");
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                Some("line1\nline2")
            );
            assert!(matches!(
                e.terminal_hover.as_ref().map(|h| &h.target),
                Some(crate::terminal::TermLinkTarget::Url(u)) if u == "https://example.com"
            ));
        });

        // Streaming TermOutput with increased scrollback_count keeps scrolled-up
        // remote display_offset anchored instead of drifting down on the next scroll.
        hub.broadcast_to_subscribers(
            7,
            ServerMsg::TermOutput {
                buf_id: 7,
                rev: 2,
                title: None,
                exited: false,
                delta: WireTermDelta {
                    cols: 40,
                    rows: 10,
                    dirty_rows: Vec::new(),
                    cursor_col: 0,
                    cursor_row: 0,
                    cursor_visible: true,
                    cursor_shape: 0,
                    modes: WireTermModes::default(),
                    scrollback_count: 30,
                    cwd: None,
                    prompt_marks: None,
                    images: None,
                },
            },
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let anchored = editor.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .remote_terminals
                    .get(&tid)
                    .is_some_and(|rt| rt.display_offset == 10 && rt.snapshot.scrollback_count == 30)
            });
            if anchored {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        editor.read_with(cx, |e, _| {
            let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
            assert_eq!(rt.snapshot.scrollback_count, 30);
            assert_eq!(rt.display_offset, 10);
            assert_eq!(rt.active_lines()[0].runs[0].text, "OLDER SCROLLBACK LINE");
        });

        // #5 OSC 52 clipboard broadcast from host -> client clipboard.
        hub.broadcast_to_subscribers(
            7,
            ServerMsg::TermClipboard {
                buf_id: 7,
                selection: "c".into(),
                text: "osc52-from-server".into(),
            },
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if cx.read_from_clipboard().and_then(|c| c.text()).as_deref()
                == Some("osc52-from-server")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("osc52-from-server")
        );

        // #1 Clipboard image paste uploads PNG and pastes staged remote path.
        editor.update(cx, |e, cx| {
            e.terminal_paste_image(
                tid,
                gpui::ImageFormat::Png,
                b"\x89PNG\r\n\x1a\nclip-shot".to_vec(),
                cx,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if !pastes.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let pasted_img_path = pastes.lock().unwrap()[0].1.clone();
        assert!(pasted_img_path.ends_with(".png"), "{pasted_img_path}");
        assert_eq!(
            std::fs::read(&pasted_img_path).unwrap(),
            b"\x89PNG\r\n\x1a\nclip-shot"
        );

        // #9 SpawnTerminal from client opens the new remote terminal buffer.
        editor.update(cx, |e, cx| {
            e.multiplexer_spawn_remote_terminal("box", None, cx);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if editor.read_with(cx, |e, _| e.active.name == "box:*terminal-2*") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        editor.update(cx, |e, cx| {
            assert_eq!(e.active.name, "box:*terminal-2*");
            assert_eq!(spawned.lock().unwrap()[0], "/work/sub");
            e.multiplexer_disconnect("box", cx);
        });

        server.stop("test done");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn remote_terminal_magit_opens_remote_repo_without_stealing_host_focus(
        cx: &mut TestAppContext,
    ) {
        test_context(cx);
        let repo_root = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let repo_sub = format!("{repo_root}/src");
        let non_repo = std::env::temp_dir().join(format!(
            "macros-e2e-non-repo-{}-{}",
            std::process::id(),
            crate::multiplexer::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&non_repo).unwrap();
        let non_repo_s = non_repo.to_string_lossy().into_owned();

        let host = cx.new(Editor::new);
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        host.update(cx, |e, cx| {
            // Register a lightweight `magit-status-in` stub on the host so the
            // test runs fast without shelling out to `git` in CI, while still
            // exercising real `gix::discover`, `multiplexer_eval_and_intercept`,
            // `render-buffer "*magit*"`, host focus restoration, and wire sync.
            e.script
                .eval(
                    r#"(define *test-magit-opened-dir* "")
                       (define (magit-status-in dir)
                         (set! *test-magit-opened-dir* dir)
                         (render-buffer "*magit*" "magit-status"
                           (string-append "Head: main\nRepo: " dir "\n")
                           (list (list 0 "magit-section-heading"))))"#,
                )
                .unwrap();
            e.switch_to_doc(make_document("host.rs".into(), None, "fn host() {}"));
            e.start_multiplexer_host(
                transport,
                AuthPolicy::Token {
                    token: "magit-tok".into(),
                    level: AccessLevel::Owner,
                },
                "box".into(),
                cx,
            );
        });

        let client = cx.new(Editor::new);
        client.update(cx, |e, cx| {
            e.multiplexer_connect(
                "box".into(),
                format!("https://127.0.0.1:{}", addr.port()),
                Some("magit-tok".into()),
                Some(fp.clone()),
                false,
                cx,
            );
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("box")
                    .is_some_and(|c| c.connected)
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| c.connected)
        }));

        // Simulate an active remote terminal on `box` whose live OSC 7 CWD is
        // inside a subdirectory of a real git repository (`repo_sub`).
        client.update(cx, |e, cx| {
            let mut doc = make_document("box:*terminal*".into(), None, "");
            doc.remote = Some(Box::new(multiplexer_client::RemoteDocHandle {
                host_alias: "box".into(),
                remote_buf_id: 99,
                remote_name: "*terminal*".into(),
                kind: BufferKind::Terminal,
                rev: 0,
                inflight: None,
                pending: vec![],
                remote_peers: vec![],
                disconnected: false,
                suppress_send: false,
                last_sent_scroll: None,
            }));
            let tid = multiplexer_client::REMOTE_TERM_ID_BIT | doc.id;
            e.multiplexer_clients.remote_terminals.insert(
                tid,
                multiplexer_client::RemoteTerminalState::new(
                    tid,
                    "box:*terminal*".into(),
                    "box".into(),
                    99,
                    WireTermSnapshot {
                        cols: 80,
                        rows: 24,
                        cursor_visible: true,
                        cwd: Some(repo_sub.clone()),
                        ..Default::default()
                    },
                ),
            );
            e.switch_to_doc(doc);
            e.multiplexer_open_remote_magit("box", None, cx);
        });

        // Wait until client receives `box:*magit*` AND its rendered TextSnapshot.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let got = client.read_with(cx, |e, _| {
                e.active.name == "box:*magit*" && e.active.buffer.full_text().contains("Head: main")
            });
            if got {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        client.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "box:*magit*");
            let text = e.active.buffer.full_text();
            assert!(
                text.contains("Head: main"),
                "unexpected magit text: {text:?} (status={:?})",
                e.status
            );
            assert!(
                text.contains(&repo_root),
                "expected repo root {repo_root} in {text}"
            );
            assert_eq!(
                e.active.line_faces.get(&0).map(|s| s.as_str()),
                Some("magit-section-heading")
            );
        });

        // Host's active buffer stayed on `host.rs` (never stolen by remote Magit!).
        host.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "host.rs");
            let opened = e
                .script
                .eval("*test-magit-opened-dir*")
                .unwrap()
                .value
                .unwrap();
            assert_eq!(
                std::fs::canonicalize(opened.trim_matches('"')).unwrap(),
                std::path::PathBuf::from(&repo_root)
            );
        });

        // Non-git directory returns "Not inside a git repository" and keeps
        // client on `box:*terminal*`.
        client.update(cx, |e, cx| {
            e.switch_to_buffer("box:*terminal*", cx);
            for rt in e.multiplexer_clients.remote_terminals.values_mut() {
                rt.snapshot.cwd = Some(non_repo_s.clone());
            }
            e.multiplexer_open_remote_magit("box", None, cx);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| e.status.contains("Not inside a git repository")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        client.update(cx, |e, cx| {
            assert_eq!(e.active.name, "box:*terminal*");
            assert!(
                e.status.contains("Not inside a git repository"),
                "expected error status, got {:?}",
                e.status
            );
            e.multiplexer_disconnect("box", cx);
        });
        host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
        let _ = std::fs::remove_dir_all(&non_repo);
    }

    fn tiny_test_png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([r, g, b, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    }

    #[gpui::test]
    fn remote_writer_saved_buffer_image_upload_dedup_and_blob_fetch(cx: &mut TestAppContext) {
        test_context(cx);
        let tmp =
            std::env::temp_dir().join(format!("macros-mux-prose-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let blog_dir = tmp.join("blog");
        let client_dir = tmp.join("client-desktop");
        std::fs::create_dir_all(&blog_dir).unwrap();
        std::fs::create_dir_all(&client_dir).unwrap();

        let post_path = blog_dir.join("post.md");
        std::fs::write(&post_path, "# Draft\n\nIntro paragraph.\n").unwrap();
        let png_a = tiny_test_png(240, 80, 30);
        let png_b = tiny_test_png(30, 120, 240);
        let local_png_a = client_dir.join("chart.png");
        std::fs::write(&local_png_a, &png_a).unwrap();

        let host = cx.new(Editor::new);
        let client = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let url = format!("https://localhost:{}", addr.port());

        let post_buf_id = host.update(cx, |e, cx| {
            let mut doc = make_document(
                "post.md".into(),
                Some(post_path.clone()),
                "# Draft\n\nIntro paragraph.\n",
            );
            let mut pdoc = super::prosebuf::ProseDoc::new(
                "markdown".into(),
                Some("markdown".into()),
                crate::prose::ProseView::default(),
            );
            pdoc.sync("# Draft\n\nIntro paragraph.\n");
            doc.prose = Some(Box::new(pdoc));
            doc.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new("prose-mode"));
            let id = doc.id;
            e.switch_to_doc(doc);
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-rw".into(),
                    level: AccessLevel::ReadWrite,
                },
                "workstation".into(),
                cx,
            );
            id
        });

        // Connect client Editor and open the remote Writer buffer.
        client.update(cx, |e, cx| {
            e.multiplexer_connect(
                "box".into(),
                url.clone(),
                Some("t-rw".into()),
                Some(fp.clone()),
                false,
                cx,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("box")
                    .is_some_and(|c| {
                        c.connected && c.remote_buffers.iter().any(|b| b.buf_id == post_buf_id)
                    })
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        client.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("box", "post.md", cx);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| {
                e.active.name == "box:post.md"
                    && e.active.prose.is_some()
                    && e.active.buffer.full_text().contains("Intro paragraph.")
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Drop a client-local PNG onto the remote Writer buffer.
        client.update(cx, |e, cx| {
            let end = e.active.buffer.len();
            e.move_to(end, cx);
            e.prose_drop_images(&[&local_png_a], None, cx);
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let synced_on_host = host.read_with(cx, |e, _| {
                e.doc_by_id(post_buf_id)
                    .is_some_and(|d| d.buffer.full_text().contains("![](assets/chart.png)"))
            });
            let cached_on_client = client.read_with(cx, |e, _| {
                e.active.prose_remote_blobs.contains_key("assets/chart.png")
                    && e.active
                        .buffer
                        .full_text()
                        .contains("![](assets/chart.png)")
            });
            if synced_on_host && cached_on_client {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Host placed the image beside post.md in blog/assets/chart.png.
        let placed = blog_dir.join("assets/chart.png");
        assert!(placed.exists(), "expected {} on host", placed.display());
        assert_eq!(std::fs::read(&placed).unwrap(), png_a);

        // Client inserted clean relative Markdown and warmed its remote blob cache.
        client.read_with(cx, |e, _| {
            assert!(
                e.active
                    .buffer
                    .full_text()
                    .contains("![](assets/chart.png)")
            );
            let cached = e
                .active
                .prose_remote_blobs
                .get("assets/chart.png")
                .expect("client should map assets/chart.png to cached blob");
            assert_eq!(std::fs::read(cached).unwrap(), png_a);
        });

        // Direct HTTP verification on background thread (while GPUI pumps host requests):
        // 1) Duplicate identical upload reuses assets/chart.png.
        // 2) Different bytes with same filename gets assets/chart-2.png.
        // 3) Host serves blob bytes at GET /v1/blobs/{sha256}.
        // 4) Non-image extension on ?buf_id=... is rejected with 400.
        let url_c = url.clone();
        let fp_c = fp.clone();
        let png_a_c = png_a.clone();
        let png_b_c = png_b.clone();
        let http_thread = std::thread::spawn(move || {
            let dup = crate::multiplexer::client::upload_buffer_image(
                &url_c,
                Some("t-rw"),
                Some(&fp_c),
                post_buf_id,
                "chart.png",
                &png_a_c,
            )
            .unwrap();
            assert_eq!(dup.markdown_src.as_deref(), Some("assets/chart.png"));
            assert!(!dup.staged);

            let diff = crate::multiplexer::client::upload_buffer_image(
                &url_c,
                Some("t-rw"),
                Some(&fp_c),
                post_buf_id,
                "chart.png",
                &png_b_c,
            )
            .unwrap();
            assert_eq!(diff.markdown_src.as_deref(), Some("assets/chart-2.png"));
            assert!(!diff.staged);

            let fetched = crate::multiplexer::client::fetch_blob(
                &url_c,
                Some("t-rw"),
                Some(&fp_c),
                &diff.sha256,
            )
            .unwrap();
            assert_eq!(fetched, png_b_c);

            let bad = crate::multiplexer::client::upload_buffer_image(
                &url_c,
                Some("t-rw"),
                Some(&fp_c),
                post_buf_id,
                "main.rs",
                b"fn main() {}",
            );
            assert!(bad.is_err(), "non-image extension must be rejected");
        });
        while !http_thread.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        http_thread.join().unwrap();

        assert_eq!(
            std::fs::read(blog_dir.join("assets/chart-2.png")).unwrap(),
            png_b
        );

        client.update(cx, |e, cx| e.multiplexer_disconnect("box", cx));
        host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn remote_writer_unsaved_buffer_stages_image_and_relocates_on_save_as(cx: &mut TestAppContext) {
        test_context(cx);
        let tmp =
            std::env::temp_dir().join(format!("macros-mux-prose-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let uploads_dir = tmp.join("host-uploads");
        let blog_dir = tmp.join("blog");
        let client_dir = tmp.join("client-desktop");
        std::fs::create_dir_all(&uploads_dir).unwrap();
        std::fs::create_dir_all(&blog_dir).unwrap();
        std::fs::create_dir_all(&client_dir).unwrap();

        let png_bytes = tiny_test_png(40, 200, 110);
        let local_png = client_dir.join("diagram.png");
        std::fs::write(&local_png, &png_bytes).unwrap();
        let final_doc_path = blog_dir.join("final.md");

        let host = cx.new(Editor::new);
        let client = cx.new(Editor::new);

        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();
        let url = format!("https://localhost:{}", addr.port());

        let draft_buf_id = host.update(cx, |e, cx| {
            // Create an UNSAVED Writer buffer (`path: None`).
            e.prose_open_buffer("untitled.md".into(), "# Notes\n".into(), cx);
            let id = e.active.id;
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-owner".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            if let Some(h) = &e.multiplexer_host {
                h.sync.lock().unwrap().uploads_dir_override = Some(uploads_dir.clone());
            }
            id
        });

        client.update(cx, |e, cx| {
            e.multiplexer_connect(
                "box".into(),
                url.clone(),
                Some("t-owner".into()),
                Some(fp.clone()),
                false,
                cx,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| {
                e.multiplexer_clients
                    .connections
                    .get("box")
                    .is_some_and(|c| {
                        c.connected && c.remote_buffers.iter().any(|b| b.buf_id == draft_buf_id)
                    })
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        client.update(cx, |e, cx| {
            e.multiplexer_open_remote_buffer("box", "untitled.md", cx);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            if client.read_with(cx, |e, _| {
                e.active.name == "box:untitled.md"
                    && e.active.prose.is_some()
                    && e.active.buffer.full_text().contains("# Notes")
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. Drop local PNG onto the unsaved remote Writer buffer → stages under host uploads_dir.
        client.update(cx, |e, cx| {
            let end = e.active.buffer.len();
            e.move_to(end, cx);
            e.prose_drop_images(&[&local_png], None, cx);
        });

        let uploads_canon = std::fs::canonicalize(&uploads_dir).unwrap();
        let uploads_prefix = uploads_canon.to_string_lossy().into_owned();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let host_has_staged = host.read_with(cx, |e, _| {
                e.doc_by_id(draft_buf_id).is_some_and(|d| {
                    let t = d.buffer.full_text();
                    t.contains(&uploads_prefix) && t.contains("diagram.png")
                })
            });
            let client_has_staged = client.read_with(cx, |e, _| {
                let t = e.active.buffer.full_text();
                t.contains(&uploads_prefix) && t.contains("diagram.png")
            });
            if host_has_staged && client_has_staged {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Type alt text inside `![|](staged_path)` on client, then SaveAs via `write_file`.
        client.update(cx, |e, cx| {
            let p = e.point();
            e.edit(p..p, "System");
            assert!(
                e.active.buffer.full_text().contains("![System]("),
                "expected alt text inside image block, got: {:?}",
                e.active.buffer.full_text()
            );
            e.write_file(&final_doc_path.to_string_lossy(), true, cx);
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let saved_on_disk = final_doc_path.exists()
                && std::fs::read_to_string(&final_doc_path)
                    .unwrap_or_default()
                    .contains("![System](assets/diagram.png)");
            let client_rewritten = client.read_with(cx, |e, _| {
                e.active
                    .buffer
                    .full_text()
                    .contains("![System](assets/diagram.png)")
                    && e.active
                        .prose_remote_blobs
                        .contains_key("assets/diagram.png")
            });
            if saved_on_disk && client_rewritten {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // Verify disk contents, relocated image, and host cleanup of staged copy.
        let disk_md = std::fs::read_to_string(&final_doc_path).unwrap();
        assert!(
            disk_md.contains("![System](assets/diagram.png)"),
            "saved file should contain rewritten relative path with preserved alt text, got:\n{disk_md}"
        );
        assert!(
            !disk_md.contains(&uploads_prefix),
            "staged upload path should be completely rewritten"
        );
        let relocated = blog_dir.join("assets/diagram.png");
        assert!(
            relocated.exists(),
            "expected relocated image at {}",
            relocated.display()
        );
        assert_eq!(std::fs::read(&relocated).unwrap(), png_bytes);

        client.read_with(cx, |e, _| {
            assert!(
                e.active
                    .buffer
                    .full_text()
                    .contains("![System](assets/diagram.png)")
            );
            assert!(
                e.active
                    .prose_remote_blobs
                    .contains_key("assets/diagram.png"),
                "client remote blob map should be updated to assets/diagram.png"
            );
        });

        client.update(cx, |e, cx| e.multiplexer_disconnect("box", cx));
        host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn gui_host_terminal_resize_handoff_does_not_clobber_remote_client(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let host = cx.new(Editor::new);
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

        let (buf_id, tid) = host.update(cx, |e, cx| {
            e.make_terminal(
                crate::script::MakeTerminalArgs {
                    id: 901,
                    name: "*handoff-term*".into(),
                    program: String::new(),
                    args: Vec::new(),
                    directory: String::new(),
                    env: Default::default(),
                },
                cx,
            );
            let tid = e
                .active_terminal_id()
                .expect("expected local terminal to open");
            let buf_id = e.active.id;
            // Desktop layout measures the terminal pane at 120x40.
            assert!(e.terminal_resize_fit(tid, 120, 40, 8, 16));
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-owner".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            (buf_id, tid)
        });

        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        host.update(cx, |e, cx| {
            // 1. Remote iOS client resizes terminal to 48x22.
            e.multiplexer_handle_client_msg(
                7,
                &owner,
                ClientMsg::TermResize {
                    buf_id,
                    cols: 48,
                    rows: 22,
                },
                cx,
            );
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 48,
                    screen_lines: 22,
                }
            );

            // 2. Desktop GUI redraws at unchanged 120x40 -> MUST NOT clobber 48x22!
            assert!(!e.terminal_resize_fit(tid, 120, 40, 8, 16));
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 48,
                    screen_lines: 22,
                }
            );

            // 3. Desktop user types locally -> hands PTY size back to 120x40.
            e.terminal_input(tid, b"x".to_vec(), cx);
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 120,
                    screen_lines: 40,
                }
            );

            // 4. Remote iOS client focuses/types -> reclaims 48x22.
            e.multiplexer_handle_client_msg(
                7,
                &owner,
                ClientMsg::TermFocus {
                    buf_id,
                    focused: true,
                },
                cx,
            );
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 48,
                    screen_lines: 22,
                }
            );

            // 5. Remote iOS client disconnects -> hands PTY size back to desktop 120x40.
            e.handle_multiplexer_host_request(MultiplexerHostRequest::ClientDisconnected(7), cx);
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 120,
                    screen_lines: 40,
                }
            );

            e.stop_multiplexer_host("test done", cx);
        });
    }

    #[gpui::test]
    fn gui_host_streams_opt_in_syntax_highlights_and_theme_palette(cx: &mut gpui::TestAppContext) {
        use crate::multiplexer::transport::local_https::client_tls_config;
        use ::net::ws;
        use rustls::pki_types::ServerName;
        use rustls::{ClientConnection, StreamOwned};
        use std::net::TcpStream;

        test_context(cx);
        let host = cx.new(Editor::new);
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        let rust_buf_id = host.update(cx, |e, cx| {
            cx.update_global::<crate::theme::Theme, ()>(|t, _| {
                t.set_active_name("macros-dark");
                t.set("background", crate::theme::rgb(0x18181a));
                t.set("foreground", crate::theme::rgb(0xd8dee9));
                t.set("keyword", crate::theme::rgb(0x83d6c5));
            });
            e.active.name = "lib.rs".into();
            e.active.modes = crate::mode::ModeStack::with_major(
                crate::mode::Mode::new("rust").with_language("rust"),
            );
            e.active.highlighter = highlights::Highlighter::for_language("rust");
            let end = e.active.buffer.len();
            e.edit(0..end, "fn add(a: i32) -> i32 { a + 1 }\n");
            e.parse_full();
            let id = e.active.id;
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-owner".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            id
        });

        let connect_raw = move |name: &str, caps: Vec<String>| {
            let tls_cfg = client_tls_config(Some(&fp)).unwrap();
            let sock = TcpStream::connect(addr).unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let conn =
                ClientConnection::new(tls_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
            let tls = StreamOwned::new(conn, sock);
            let mut ws = ws::client_with_config(
                &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
                &[("Authorization", "Bearer t-owner")],
                tls,
                None,
            )
            .unwrap();
            let hello = serde_json::to_string(&ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: name.into(),
                capabilities: caps,
            })
            .unwrap();
            ws.send(ws::Message::Text(hello)).unwrap();
            ws
        };

        // Run background WS handshake/reads on a helper thread so GPUI foreground stays responsive.
        let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let ios_thread = std::thread::spawn(move || {
            let read_msg = |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>| -> Result<ServerMsg, String> {
                let frame = ws.read().map_err(|e| format!("ws read: {e}"))?;
                let txt = frame.to_text().map_err(|e| format!("ws text: {e}"))?;
                serde_json::from_str::<ServerMsg>(txt).map_err(|e| format!("json: {e}"))
            };

            let mut ios = connect_raw("ios", vec!["syntax_highlights".into(), "theme".into()]);
            let mut desktop = connect_raw("desktop", vec![]);

            // 1. Both receive Welcome; host advertises syntax_highlights & theme.
            let w_ios = read_msg(&mut ios)?;
            match w_ios {
                ServerMsg::Welcome { capabilities, .. } => {
                    if !capabilities.iter().any(|c| c == "syntax_highlights")
                        || !capabilities.iter().any(|c| c == "theme")
                    {
                        return Err(format!("missing capabilities: {capabilities:?}"));
                    }
                }
                other => return Err(format!("expected Welcome for ios, got {other:?}")),
            }
            let w_desktop = read_msg(&mut desktop)?;
            if !matches!(w_desktop, ServerMsg::Welcome { .. }) {
                return Err(format!("expected Welcome for desktop, got {w_desktop:?}"));
            }

            // 2. iOS immediately receives ThemePalette; desktop does not.
            let t_ios = read_msg(&mut ios)?;
            match t_ios {
                ServerMsg::ThemePalette { theme } => {
                    if theme.name.as_deref() != Some("macros-dark")
                        || theme.faces.get("keyword").and_then(|f| f.fg.as_deref())
                            != Some("#83d6c5")
                    {
                        return Err(format!("unexpected initial theme: {theme:?}"));
                    }
                }
                other => return Err(format!("expected ThemePalette for ios, got {other:?}")),
            }

            // 3. Subscribe both to `lib.rs`.
            let sub = serde_json::to_string(&ClientMsg::Subscribe {
                buf_id: rust_buf_id,
                last_seen_rev: None,
                viewport: None,
            })
            .unwrap();
            ios.send(ws::Message::Text(sub.clone())).unwrap();
            desktop.send(ws::Message::Text(sub)).unwrap();

            let snap_ios = read_msg(&mut ios)?;
            if !matches!(snap_ios, ServerMsg::TextSnapshot { .. }) {
                return Err(format!("expected TextSnapshot for ios, got {snap_ios:?}"));
            }
            let hl_ios = read_msg(&mut ios)?;
            match hl_ios {
                ServerMsg::SyntaxHighlights {
                    buf_id,
                    spans,
                    language,
                    ..
                } => {
                    if buf_id != rust_buf_id
                        || language.as_deref() != Some("rust")
                        || !spans.iter().any(|s| s.face == "keyword")
                    {
                        return Err(format!(
                            "unexpected highlights: {spans:?} lang={language:?}"
                        ));
                    }
                }
                other => return Err(format!("expected SyntaxHighlights for ios, got {other:?}")),
            }

            // Desktop receives TextSnapshot and then immediately Pong (no ThemePalette, no SyntaxHighlights).
            let snap_desktop = read_msg(&mut desktop)?;
            if !matches!(snap_desktop, ServerMsg::TextSnapshot { .. }) {
                return Err(format!(
                    "expected TextSnapshot for desktop, got {snap_desktop:?}"
                ));
            }
            desktop
                .send(ws::Message::Text(
                    serde_json::to_string(&ClientMsg::Ping { seq: 42 }).unwrap(),
                ))
                .unwrap();
            let pong = read_msg(&mut desktop)?;
            if pong != (ServerMsg::Pong { seq: 42 }) {
                return Err(format!(
                    "expected Pong for desktop (no extra frames), got {pong:?}"
                ));
            }

            // 4. Signal main test thread to mutate host theme + text, then verify live updates.
            let _ = done_tx.send(Ok(()));

            let mut got_updated_theme = false;
            let mut got_updated_hl = false;
            while !(got_updated_theme && got_updated_hl) {
                match read_msg(&mut ios)? {
                    ServerMsg::ThemePalette { theme } => {
                        if theme.faces.get("keyword").and_then(|f| f.fg.as_deref())
                            == Some("#ff00aa")
                        {
                            got_updated_theme = true;
                        }
                    }
                    ServerMsg::SyntaxHighlights { spans, .. } => {
                        if spans.iter().any(|s| s.face == "comment") {
                            got_updated_hl = true;
                        }
                    }
                    ServerMsg::TextDelta { .. } => {}
                    other => {
                        return Err(format!("unexpected live message on ios: {other:?}"));
                    }
                }
            }

            let _ = ios.close();
            let _ = desktop.close();
            Ok(())
        });

        // Pump GPUI foreground while phase 1..3 run.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            match done_rx.try_recv() {
                Ok(Ok(())) => break,
                Ok(Err(e)) => panic!("ws client phase 1 failed: {e}"),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let res = ios_thread.join().unwrap();
                    panic!("ws client thread exited early: {res:?}");
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for initial highlights/theme handshake"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        // Phase 4: mutate host theme face + edit Rust buffer on foreground.
        host.update(cx, |e, cx| {
            e.apply_command(
                EditorCommand::SetFace("keyword".into(), "#ff00aa".into()),
                cx,
            );
            e.edit(0..0, "// header\n");
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ios_thread.is_finished() {
            cx.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for live theme/highlight broadcasts"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        ios_thread.join().unwrap().unwrap();

        host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
    }

    #[gpui::test]
    fn gui_host_supports_mobile_duo_redo_commands_directory_suspend_and_term_notifications(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::multiplexer::protocol::BatchSubscribeItem;
        use crate::multiplexer::transport::local_https::client_tls_config;
        use ::net::ws;
        use rustls::pki_types::ServerName;
        use rustls::{ClientConnection, StreamOwned};
        use std::net::TcpStream;

        test_context(cx);
        let tmp = std::env::temp_dir().join(format!(
            "macros-gui-mobile-{}",
            crate::multiplexer::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("README.md"), "# Duo\n").unwrap();
        std::fs::write(tmp.join(".env"), "TOP_SECRET=1\n").unwrap();

        let host = cx.new(Editor::new);
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let addr = transport.local_addr();
        let fp = transport.cert_fingerprint().unwrap();

        let (code_buf_id, term_buf_id, tid) = host.update(cx, |e, cx| {
            e.process_cwd = tmp.to_string_lossy().into_owned();
            e.active.name = "app.rs".into();
            e.active.modes = crate::mode::ModeStack::with_major(
                crate::mode::Mode::new("rust").with_language("rust"),
            );
            e.keymap.define("rust", "C-c C-t", "(rust-test)");
            e.script
                .eval(r#"(begin (register-command-impl "magit") (register-command-impl "magit-status"))"#)
                .unwrap();
            e.active.highlighter = highlights::Highlighter::for_language("rust");
            let end = e.active.buffer.len();
            e.edit(0..end, "fn main() {}\n");
            e.parse_full();
            let code_id = e.active.id;

            e.make_terminal(
                crate::script::MakeTerminalArgs {
                    id: 902,
                    name: "*duo-term*".into(),
                    program: String::new(),
                    args: Vec::new(),
                    directory: String::new(),
                    env: Default::default(),
                },
                cx,
            );
            let tid = e
                .active_terminal_id()
                .expect("expected local terminal to open");
            let term_id = e.active.id;
            assert!(e.terminal_resize_fit(tid, 120, 40, 8, 16));

            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-owner".into(),
                    level: AccessLevel::Owner,
                },
                "workstation".into(),
                cx,
            );
            (code_id, term_id, tid)
        });

        let (phase1_tx, phase1_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (phase2_tx, phase2_rx) = std::sync::mpsc::channel::<()>();
        let (phase3_tx, phase3_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (phase4_tx, phase4_rx) = std::sync::mpsc::channel::<()>();

        let ws_thread = std::thread::spawn(move || {
            let tls_cfg = client_tls_config(Some(&fp)).unwrap();
            let sock = TcpStream::connect(addr).unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let conn =
                ClientConnection::new(tls_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
            let tls = StreamOwned::new(conn, sock);
            let mut ws = ws::client_with_config(
                &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
                &[("Authorization", "Bearer t-owner")],
                tls,
                None,
            )
            .unwrap();

            let send_msg = |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>,
                            msg: &ClientMsg| {
                ws.send(ws::Message::Text(serde_json::to_string(msg).unwrap()))
                    .unwrap();
            };
            let read_msg =
                |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>| -> Result<ServerMsg, String> {
                    let frame = ws.read().map_err(|e| format!("ws read: {e}"))?;
                    let txt = frame.to_text().map_err(|e| format!("ws text: {e}"))?;
                    serde_json::from_str::<ServerMsg>(txt).map_err(|e| format!("json: {e}"))
                };

            send_msg(
                &mut ws,
                &ClientMsg::Hello {
                    protocol_min: 1,
                    protocol_max: 1,
                    client_name: "iphone-duo".into(),
                    capabilities: vec![
                        "syntax_highlights".into(),
                        "term_notifications".into(),
                        "redo".into(),
                        "commands".into(),
                        "directory".into(),
                        "suspend_resume".into(),
                        "batch_subscribe".into(),
                    ],
                },
            );

            // 1. Welcome advertises all mobile capabilities.
            match read_msg(&mut ws)? {
                ServerMsg::Welcome { capabilities, .. } => {
                    for cap in [
                        "redo",
                        "term_notifications",
                        "commands",
                        "directory",
                        "suspend_resume",
                        "batch_subscribe",
                    ] {
                        if !capabilities.iter().any(|c| c == cap) {
                            return Err(format!("missing capability {cap}: {capabilities:?}"));
                        }
                    }
                }
                other => return Err(format!("expected Welcome, got {other:?}")),
            }

            // 2. BatchSubscribe subscribes to both unfolded Duo panes in one frame.
            send_msg(
                &mut ws,
                &ClientMsg::BatchSubscribe {
                    buffers: vec![
                        BatchSubscribeItem {
                            buf_id: code_buf_id,
                            last_seen_rev: None,
                            viewport: None,
                        },
                        BatchSubscribeItem {
                            buf_id: term_buf_id,
                            last_seen_rev: None,
                            viewport: None,
                        },
                    ],
                },
            );
            let mut got_text = false;
            let mut got_hl = false;
            let mut got_term = false;
            while !(got_text && got_hl && got_term) {
                match read_msg(&mut ws)? {
                    ServerMsg::TextSnapshot { buf_id, .. } if buf_id == code_buf_id => {
                        got_text = true;
                    }
                    ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                        got_hl = true;
                    }
                    ServerMsg::TermSnapshot { buf_id, .. } if buf_id == term_buf_id => {
                        got_term = true;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected batch sub msg: {other:?}")),
                }
            }

            // 3. ListCommands for `app.rs` puts mode-bound `rust-test` first with key `C-c C-t`.
            send_msg(
                &mut ws,
                &ClientMsg::ListCommands {
                    req_id: 1,
                    buf_id: Some(code_buf_id),
                    query: Some("rust-test".into()),
                },
            );
            loop {
                match read_msg(&mut ws)? {
                    ServerMsg::CommandList {
                        req_id: 1,
                        commands,
                    } => {
                        if !commands.iter().any(|c| {
                            c.name == "rust-test"
                                && c.key.as_deref() == Some("C-c C-t")
                                && c.mode.as_deref() == Some("rust")
                        }) {
                            return Err(format!("missing rust-test command: {commands:?}"));
                        }
                        break;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("expected CommandList, got {other:?}")),
                }
            }

            // 3b. ListCommands with query="magit" surfaces Scheme-registered commands (`magit`, `magit-status`), exact match first.
            send_msg(
                &mut ws,
                &ClientMsg::ListCommands {
                    req_id: 11,
                    buf_id: Some(code_buf_id),
                    query: Some("magit".into()),
                },
            );
            loop {
                match read_msg(&mut ws)? {
                    ServerMsg::CommandList {
                        req_id: 11,
                        commands,
                    } => {
                        let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
                        if names.first() != Some(&"magit") || !names.contains(&"magit-status") {
                            return Err(format!(
                                "expected magit & magit-status in CommandList, got: {names:?}"
                            ));
                        }
                        break;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("expected CommandList, got {other:?}")),
                }
            }

            // 4. ListDirectory returns `src` dir then `README.md`, excluding `.env`.
            send_msg(
                &mut ws,
                &ClientMsg::ListDirectory {
                    req_id: 2,
                    path: None,
                },
            );
            loop {
                match read_msg(&mut ws)? {
                    ServerMsg::DirectoryListing {
                        req_id: 2, entries, ..
                    } => {
                        if entries.len() != 2
                            || entries[0].name != "src"
                            || !entries[0].is_dir
                            || entries[1].name != "README.md"
                        {
                            return Err(format!("unexpected directory listing: {entries:?}"));
                        }
                        break;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("expected DirectoryListing, got {other:?}")),
                }
            }

            // 5. TextEdit -> Undo -> Redo on GUI host.
            send_msg(
                &mut ws,
                &ClientMsg::TextEdit {
                    buf_id: code_buf_id,
                    base_rev: 0,
                    client_op_id: 10,
                    edits: vec![ByteEdit::new(0, 0, "// duo\n")],
                },
            );
            // Drain TextDelta + SyntaxHighlights for edit.
            let mut got_edit_delta = false;
            let mut got_edit_hl = false;
            while !(got_edit_delta && got_edit_hl) {
                match read_msg(&mut ws)? {
                    ServerMsg::TextDelta { buf_id, .. } if buf_id == code_buf_id => {
                        got_edit_delta = true;
                    }
                    ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                        got_edit_hl = true;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected edit msg: {other:?}")),
                }
            }

            send_msg(
                &mut ws,
                &ClientMsg::TextUndo {
                    buf_id: code_buf_id,
                    redo: false,
                },
            );
            let mut got_undo_delta = false;
            let mut got_undo_hl = false;
            while !(got_undo_delta && got_undo_hl) {
                match read_msg(&mut ws)? {
                    ServerMsg::TextDelta { buf_id, .. } if buf_id == code_buf_id => {
                        got_undo_delta = true;
                    }
                    ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                        got_undo_hl = true;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected undo msg: {other:?}")),
                }
            }

            send_msg(
                &mut ws,
                &ClientMsg::TextUndo {
                    buf_id: code_buf_id,
                    redo: true,
                },
            );
            let mut got_redo_delta = false;
            let mut got_redo_hl = false;
            while !(got_redo_delta && got_redo_hl) {
                match read_msg(&mut ws)? {
                    ServerMsg::TextDelta { edits, .. }
                        if edits.iter().any(|e| e.text == "// duo\n") =>
                    {
                        got_redo_delta = true;
                    }
                    ServerMsg::SyntaxHighlights { spans, .. }
                        if spans.iter().any(|s| s.face == "comment") =>
                    {
                        got_redo_hl = true;
                    }
                    ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected redo msg: {other:?}")),
                }
            }

            // 6. Resize terminal to phone width, then Suspend -> host should restore 120x40.
            send_msg(
                &mut ws,
                &ClientMsg::TermResize {
                    buf_id: term_buf_id,
                    cols: 46,
                    rows: 22,
                },
            );
            send_msg(&mut ws, &ClientMsg::Ping { seq: 100 });
            loop {
                if matches!(read_msg(&mut ws)?, ServerMsg::Pong { seq: 100 }) {
                    break;
                }
            }
            send_msg(&mut ws, &ClientMsg::Suspend);
            send_msg(&mut ws, &ClientMsg::Ping { seq: 101 });
            loop {
                if matches!(read_msg(&mut ws)?, ServerMsg::Pong { seq: 101 }) {
                    break;
                }
            }
            let _ = phase1_tx.send(Ok(()));
            phase2_rx.recv().map_err(|e| e.to_string())?;

            // 7. Resume -> receives fresh TextSnapshot + TermSnapshot, then receives TermNotification!
            send_msg(&mut ws, &ClientMsg::Resume);
            let mut resumed_text = false;
            let mut resumed_term = false;
            while !(resumed_text && resumed_term) {
                match read_msg(&mut ws)? {
                    ServerMsg::TextSnapshot { buf_id, .. } if buf_id == code_buf_id => {
                        resumed_text = true;
                    }
                    ServerMsg::TermSnapshot { buf_id, .. } if buf_id == term_buf_id => {
                        resumed_term = true;
                    }
                    ServerMsg::SyntaxHighlights { .. }
                    | ServerMsg::TermOutput { .. }
                    | ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected resume msg: {other:?}")),
                }
            }
            let _ = phase3_tx.send(Ok(()));
            phase4_rx.recv().map_err(|e| e.to_string())?;

            // Wait for actionable TermNotification (explicit OSC 99 desktop notification).
            loop {
                match read_msg(&mut ws)? {
                    ServerMsg::TermNotification {
                        buf_id,
                        title,
                        body,
                        kind: Some(WireTermNotificationKind::Desktop),
                        notif_id,
                        ..
                    } if buf_id == term_buf_id
                        && title == "Claude"
                        && body == "Build ready"
                        && notif_id.as_deref() == Some("n-1") =>
                    {
                        break;
                    }
                    ServerMsg::TermNotification {
                        buf_id, bell: true, ..
                    } if buf_id == term_buf_id => {
                        return Err("plain shell Bell must not emit TermNotification".into());
                    }
                    ServerMsg::BufferUpdated { .. }
                    | ServerMsg::TermOutput { .. }
                    | ServerMsg::TermNotification { .. } => {}
                    other => return Err(format!("unexpected notif msg: {other:?}")),
                }
            }

            let _ = ws.close();
            Ok(())
        });

        // Pump GPUI until phase 1 (Suspend verified).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            match phase1_rx.try_recv() {
                Ok(Ok(())) => break,
                Ok(Err(e)) => panic!("phase 1 failed: {e}"),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    assert!(std::time::Instant::now() < deadline, "timed out in phase 1");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    panic!("ws_thread died early: {:?}", ws_thread.join().unwrap());
                }
            }
        }

        // Verify Suspend released terminal resize back to desktop 120x40 and redo text stuck!
        host.read_with(cx, |e, _| {
            assert_eq!(
                e.terminals[&tid].size(),
                crate::terminal::TermSize {
                    columns: 120,
                    screen_lines: 40,
                }
            );
            let doc = e.doc_by_id(code_buf_id).unwrap();
            assert_eq!(doc.buffer.full_text(), "// duo\nfn main() {}\n");
        });
        let _ = phase2_tx.send(());

        // Pump GPUI until phase 3 (Resume snapshots received).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            match phase3_rx.try_recv() {
                Ok(Ok(())) => break,
                Ok(Err(e)) => panic!("phase 3 failed: {e}"),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    assert!(std::time::Instant::now() < deadline, "timed out in phase 3");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    panic!("ws_thread died early: {:?}", ws_thread.join().unwrap());
                }
            }
        }

        // Emit a stray plain-shell Bell (must be filtered out) followed by an
        // explicit OSC 99 desktop notification (must arrive as TermNotification).
        let _ = phase4_tx.send(());
        host.update(cx, |e, cx| {
            e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                    id: "n-1".into(),
                    title: "Claude".into(),
                    body: "Build ready".into(),
                    ..Default::default()
                }),
                cx,
            );
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ws_thread.is_finished() {
            cx.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for TermNotification"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        ws_thread.join().unwrap().unwrap();

        host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[gpui::test]
    fn multiplexer_term_notifications_filter_noise_and_dedupe_for_ios(
        cx: &mut gpui::TestAppContext,
    ) {
        test_context(cx);
        let ed = cx.new(Editor::new);
        let transport =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let (tid, ios_outbox) = ed.update(cx, |e, cx| {
            e.make_terminal(
                crate::script::MakeTerminalArgs {
                    id: 903,
                    name: String::new(),
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "sleep 30".into()],
                    directory: "/tmp".into(),
                    env: Default::default(),
                },
                cx,
            );
            let tid = e
                .active_terminal_id()
                .expect("expected local terminal to open");
            e.start_multiplexer_host(
                transport.clone(),
                AuthPolicy::Token {
                    token: "t-owner".into(),
                    level: AccessLevel::Owner,
                },
                "test-host".into(),
                cx,
            );
            let owner = PeerPermissions::for_level(AccessLevel::Owner);
            let (_ios_id, outbox) = e
                .multiplexer_host
                .as_ref()
                .unwrap()
                .hub
                .register_client_with_token(
                    "ios-test".into(),
                    "ios-test".into(),
                    owner,
                    None,
                    crate::multiplexer::server::ClientCaps {
                        allow_term_notifications: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            (tid, outbox)
        });
        let drain_notifs = || -> Vec<ServerMsg> {
            ios_outbox
                .drain_batch()
                .0
                .into_iter()
                .filter(|m| matches!(m, ServerMsg::TermNotification { .. }))
                .collect()
        };

        // 1. Short shell command start + finish + stray plain-shell BEL -> ZERO TermNotifications.
        ed.update(cx, |e, cx| {
            e.on_terminal_event(tid, crate::terminal::TermEvent::Command("ls".into()), cx);
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Prompt(rustty::PromptMark::CommandExecuted),
                cx,
            );
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Prompt(rustty::PromptMark::CommandFinished {
                    exit_code: Some(0),
                }),
                cx,
            );
            e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
        });
        assert!(
            drain_notifs().is_empty(),
            "command start, short ls, and plain shell bell must not send TermNotification"
        );

        // 2. Switch to AI agent: running BEL sends EXACTLY ONE AgentFinished notification
        //    (not double-fired as Bell + AgentFinished), and oscillating again is deduped.
        ed.update(cx, |e, cx| {
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Command("claude".into()),
                cx,
            );
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Title("✳ Claude Code".into()),
                cx,
            );
            let _ = ios_outbox.drain_batch();
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Title("⠋ Working".into()),
                cx,
            );
            e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
            // Oscillate again without user input -> deduped on wire!
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Progress(rustty::ProgressState::Indeterminate),
                cx,
            );
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Progress(rustty::ProgressState::Hidden),
                cx,
            );
        });
        let agent_notifs = drain_notifs();
        assert_eq!(
            agent_notifs.len(),
            1,
            "running agent BEL + oscillation must emit exactly one TermNotification: {agent_notifs:?}"
        );
        assert!(matches!(
            agent_notifs[0],
            ServerMsg::TermNotification {
                bell: true,
                command_running: false,
                kind: Some(WireTermNotificationKind::AgentFinished),
                ..
            }
        ));

        // 3. Remote input resets the wire latch so the next turn notifies iOS again,
        //    and OSC 99 Low urgency is ignored while Normal/Critical carry structured metadata.
        ed.update(cx, |e, cx| {
            e.terminal_input_remote(tid, b"next\r".to_vec(), cx);
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                    id: "low-1".into(),
                    title: "Claude".into(),
                    body: "Background".into(),
                    urgency: rustty::NotificationUrgency::Low,
                    ..Default::default()
                }),
                cx,
            );
            e.on_terminal_event(
                tid,
                crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                    id: "turn-2".into(),
                    title: "Claude".into(),
                    body: "Ready".into(),
                    urgency: rustty::NotificationUrgency::Normal,
                    ..Default::default()
                }),
                cx,
            );
            // Once OSC 99 has been used, subsequent BELs must not emit duplicate wire notifications.
            e.terminal_input_remote(tid, b"more\r".to_vec(), cx);
            e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
        });
        let osc_notifs = drain_notifs();
        assert_eq!(
            osc_notifs.len(),
            1,
            "expected only the Normal OSC 99 notification (no Low, no post-OSC99 BEL): {osc_notifs:?}"
        );
        assert!(matches!(
            &osc_notifs[0],
            ServerMsg::TermNotification {
                title,
                body,
                kind: Some(WireTermNotificationKind::Desktop),
                notif_id,
                urgency: Some(1),
                ..
            } if title == "Claude" && body == "Ready" && notif_id.as_deref() == Some("turn-2")
        ));

        ed.update(cx, |e, cx| {
            e.on_terminal_event(tid, crate::terminal::TermEvent::Exit, cx);
            e.stop_multiplexer_host("test done", cx);
        });
    }
}
