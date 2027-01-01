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

mod http;
mod hub;
#[cfg(test)]
mod tests;
mod ws_session;

pub use http::stage_upload_in_dir;
#[cfg(test)]
use http::{percent_decode_utf8, sanitize_upload_filename};
pub use hub::MultiplexerHub;
pub(crate) use hub::{ClientCaps, ClientOutbox};

use http::serve_connection;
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

/// Helper to generate a new random session ID for a multiplexer host.
pub fn new_session_id() -> String {
    random_hex(12).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
}
