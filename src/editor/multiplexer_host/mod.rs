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

mod backend;
mod broadcast;
mod dispatch;
mod eval_ui;
mod files_uploads;
mod grid_hex_term;
mod layout;
#[cfg(test)]
mod tests;
mod text;

use backend::{EditorMultiplexerBackend, drain_multiplexer_host};
use files_uploads::*;

use super::*;
use crate::multiplexer::config::TransportMode;
use crate::multiplexer::grid_wire::{
    apply_grid_sheet_mutation, build_grid_viewport as wire_build_grid_viewport,
    wire_grid_cell as wire_grid_cell_from_parts,
};
use crate::multiplexer::ot::RevisionLog;
use crate::multiplexer::prose_wire::{
    collect_prose_images, insert_blob_bounded, is_prose_major_mode, validate_and_place_buffer_image,
};
use crate::multiplexer::protocol::{
    BufferSummary, ByteEdit, ClientMsg, DecorationState, ErrorCode, GridAppliedDelta, GridMeta,
    GridMutation, GridSheetMeta, GridViewportData, HexMutation, PromptKind, RemoteLspKind,
    RemoteLspResult, SearchHit, ServerMsg, SpecialInput, TextMeta, UploadResponse, ViewportHint,
    WireCommandInfo, WireDiagnostic, WireGridCell, WireLineImage, WirePaneLayout, WireTabGroup,
    WireTermNotificationKind, WireTermSearchMatch, WireTermSnapshot, WireThemePalette,
    WireTransientColumn, WireTransientRow, parse_transient_switch,
};
use crate::multiplexer::server::{
    ActivePairing, ConnectedClientInfo, MultiplexerBackend, MultiplexerHub, MultiplexerServer,
};
use crate::multiplexer::term_wire::{
    TermDeltaTracker, TerminalResizeTracker, build_wire_term_snapshot, snapshot_rows_and_marks,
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
pub(in crate::editor) struct TermNotificationPayload {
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
    term_delta: TermDeltaTracker,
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
    pub(in crate::editor) host_name: String,
    cwd: String,
    /// Resolved Tailscale owner identity preserved across live auth policy toggles.
    pub(in crate::editor) owner_user_id: Option<u64>,
    pub(in crate::editor) owner_login: Option<String>,
    pub(in crate::editor) host_is_tagged: bool,
    pub(in crate::editor) exclude_patterns: Vec<String>,
    /// Buffers explicitly shared by the user via `multiplexer-share-buffer`, overriding
    /// sensitive-buffer exclusion patterns.
    explicit_shared: HashSet<BufferId>,
    /// Buffers explicitly hidden via `multiplexer-unshare-buffer`.
    explicit_private: HashSet<BufferId>,
    /// Content-addressed blob cache (`sha256 -> bytes`) for inline images.
    blobs: HashMap<String, Vec<u8>>,
    /// Optional override for the upload staging directory (used in tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::editor) uploads_dir_override: Option<PathBuf>,
    /// Per-buffer revision logs & terminal diff caches.
    buffers: HashMap<BufferId, BufferSyncState>,
    /// Resize policy for multiplexed terminals.
    pub(in crate::editor) resize_policy: TerminalResizePolicy,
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

    pub(in crate::editor) fn doc_by_id(&self, buf_id: BufferId) -> Option<&Document> {
        if self.active.id == buf_id {
            Some(&self.active)
        } else {
            self.inactive.iter().find(|d| d.id == buf_id)
        }
    }

    pub(in crate::editor) fn doc_by_id_mut(&mut self, buf_id: BufferId) -> Option<&mut Document> {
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
}
