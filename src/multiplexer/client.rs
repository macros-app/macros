//! Native HTTPS + WebSocket client for connecting to a Macros Buffer
//! Multiplexer (`MultiplexerServer`) over `*.ts.net` (WebPKI) or local HTTPS (pinned
//! SHA-256 certificate fingerprint).

use std::io;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use rustls::{ClientConnection, StreamOwned};

use net::ws::{self, Message, WebSocket, WsConfig, WsError};

use super::config::PairUri;
use super::http::{HttpResp, connect_tls, http1_request};
pub use super::http::{default_alias_for_url, normalize_base_url, parse_endpoint};
use super::protocol::{
    BIN_TAG_DEFLATE_JSON, BIN_TAG_TERM_INPUT, BufferSummary, ClientMsg, PairExchangeRequest,
    PairExchangeResponse, ServerMsg, SessionInfo, UploadResponse, decode_binary_frame,
    encode_binary_frame, inflate_json_payload,
};
use super::{BufferId, MAX_EDIT_BYTES, MAX_HTTP_BODY, MAX_UPLOAD_BYTES};

/// Connection parameters for a remote Macros multiplexer host.
#[derive(Debug, Clone)]
pub struct MultiplexerClientConfig {
    /// Local short alias (used as `host:` prefix for remote buffers).
    pub alias: String,
    /// Base URL (`https://workstation.tail.ts.net` or `https://127.0.0.1:7433`).
    pub url: String,
    /// Optional bearer token (from pairing or static token config).
    pub token: Option<String>,
    /// Optional pinned leaf certificate SHA-256 hex fingerprint (for local HTTPS).
    pub pinned_fingerprint: Option<String>,
    /// Display name sent to the host (shown in `*multiplexer*` connected clients).
    pub client_name: String,
}

/// Events emitted by [`MultiplexerClientHandle`] to the foreground editor or CLI.
#[derive(Debug, Clone)]
pub enum MultiplexerClientEvent {
    Connected {
        alias: String,
        session: SessionInfo,
    },
    ServerMsg {
        alias: String,
        msg: ServerMsg,
    },
    Reconnecting {
        alias: String,
        attempt: u32,
        reason: String,
    },
    Disconnected {
        alias: String,
        reason: String,
    },
}

#[derive(Debug)]
enum OutboundItem {
    Msg(ClientMsg),
    TermInput { buf_id: BufferId, bytes: Vec<u8> },
    Shutdown,
}

/// Bounded client outbound queue capacity to prevent unbounded memory growth
/// if a connection stalls or disconnects while edits are queued.
const CLIENT_OUTBOUND_CAP: usize = 256;
/// Periodic WebSocket Ping keepalive interval.
const WS_PING_INTERVAL: Duration = Duration::from_secs(20);

/// Handle to a running background [`MultiplexerClient`] connection with auto-reconnect.
#[derive(Clone)]
pub struct MultiplexerClientHandle {
    cfg: MultiplexerClientConfig,
    tx: SyncSender<OutboundItem>,
    shutdown: Arc<AtomicBool>,
}

impl MultiplexerClientHandle {
    /// Spawn the background client thread and deliver events to `on_event`.
    pub fn spawn<F>(cfg: MultiplexerClientConfig, on_event: F) -> Self
    where
        F: Fn(MultiplexerClientEvent) + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<OutboundItem>(CLIENT_OUTBOUND_CAP);
        let shutdown = Arc::new(AtomicBool::new(false));
        let cfg_bg = cfg.clone();
        let shutdown_bg = shutdown.clone();

        let _ = thread::Builder::new()
            .name(format!("multiplexer-client-{}", cfg.alias))
            .spawn(move || {
                run_client_loop(cfg_bg, rx, shutdown_bg, on_event);
            });

        Self { cfg, tx, shutdown }
    }

    /// Create an already-closed dummy client handle without spawning a worker
    /// thread (for unit tests inspecting client connection UI state).
    #[cfg(test)]
    pub(crate) fn closed_for_test() -> Self {
        let (tx, _rx) = mpsc::sync_channel::<OutboundItem>(1);
        Self {
            cfg: MultiplexerClientConfig {
                alias: String::new(),
                url: String::new(),
                token: None,
                pinned_fingerprint: None,
                client_name: "test".into(),
            },
            tx,
            shutdown: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn config(&self) -> &MultiplexerClientConfig {
        &self.cfg
    }

    /// Queue a JSON [`ClientMsg`] for transmission (non-blocking; drops if full).
    pub fn send(&self, msg: ClientMsg) {
        let _ = self.tx.try_send(OutboundItem::Msg(msg));
    }

    /// Queue raw binary terminal keystrokes (`BIN_TAG_TERM_INPUT`).
    pub fn send_term_input(&self, buf_id: BufferId, bytes: Vec<u8>) {
        let _ = self.tx.try_send(OutboundItem::TermInput { buf_id, bytes });
    }

    /// Fetch a byte range of a remote Hex/binary buffer over HTTPS.
    pub fn fetch_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), String> {
        fetch_buffer_bytes(
            &self.cfg.url,
            self.cfg.token.as_deref(),
            self.cfg.pinned_fingerprint.as_deref(),
            buf_id,
            offset,
            len,
        )
    }

    /// Fetch a content-addressed binary blob (e.g. inline PNG image) over HTTPS.
    pub fn fetch_blob(&self, sha256: &str) -> Result<Vec<u8>, String> {
        fetch_blob(
            &self.cfg.url,
            self.cfg.token.as_deref(),
            self.cfg.pinned_fingerprint.as_deref(),
            sha256,
        )
    }

    /// Upload a local file to the host via `POST /v1/uploads`, returning the
    /// host-side staged path and integrity metadata.
    pub fn upload_file(&self, filename: &str, bytes: &[u8]) -> Result<UploadResponse, String> {
        upload_file(
            &self.cfg.url,
            self.cfg.token.as_deref(),
            self.cfg.pinned_fingerprint.as_deref(),
            filename,
            bytes,
        )
    }

    /// Upload an image attached to `buf_id` via `POST /v1/uploads?buf_id=<id>`,
    /// placing it beside saved buffers or staging it on the host for unsaved buffers.
    pub fn upload_buffer_image(
        &self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, String> {
        upload_buffer_image(
            &self.cfg.url,
            self.cfg.token.as_deref(),
            self.cfg.pinned_fingerprint.as_deref(),
            buf_id,
            filename,
            bytes,
        )
    }

    /// Close the connection and stop reconnecting.
    pub fn close(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(OutboundItem::Shutdown);
    }
}

/// Perform one HTTP/1.1 request over TLS (`Connection: close`) via shared [`http1_request`].
fn http_request_tls(
    url: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<HttpResp, String> {
    http_request_tls_with_timeout(
        url,
        method,
        path,
        token,
        pinned_fingerprint,
        content_type,
        body,
        Duration::from_secs(10),
    )
}

#[allow(clippy::too_many_arguments)]
fn http_request_tls_with_timeout(
    url: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
    timeout: Duration,
) -> Result<HttpResp, String> {
    let ep = parse_endpoint(url)?;
    if ep.is_plain {
        return Err("refusing cleartext HTTP for multiplexer request; use https://".into());
    }
    let mut headers: Vec<(&str, String)> = Vec::new();
    if let Some(tok) = token.filter(|t| !t.is_empty()) {
        if tok.contains(['\r', '\n']) {
            return Err("invalid bearer token: contains CR/LF".into());
        }
        headers.push(("Authorization", format!("Bearer {tok}")));
    }
    if let Some(ct) = content_type {
        headers.push(("Content-Type", ct.to_string()));
    }
    let header_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    http1_request(
        url,
        method,
        Some(path),
        &header_refs,
        body,
        pinned_fingerprint,
        timeout,
        MAX_HTTP_BODY,
    )
}

/// Exchange a one-time `macros+pair://` URI for a persistent host bearer token.
pub fn pair_exchange(
    pair_uri: &PairUri,
    client_name: &str,
) -> Result<PairExchangeResponse, String> {
    let payload = serde_json::to_vec(&PairExchangeRequest {
        code: pair_uri.code.clone(),
        client_name: client_name.to_string(),
    })
    .map_err(|e| format!("serialize PairExchangeRequest failed: {e}"))?;

    let resp = http_request_tls(
        &pair_uri.base_url(),
        "POST",
        "/v1/pair/exchange",
        None,
        pair_uri.fingerprint.as_deref(),
        Some("application/json"),
        &payload,
    )?;

    if resp.status != 200 {
        let text = String::from_utf8_lossy(&resp.body);
        return Err(format!("pairing failed (HTTP {}): {}", resp.status, text));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| format!("invalid pairing exchange response: {e}"))
}

/// Query `/v1/session` over HTTPS.
pub fn fetch_session_info(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
) -> Result<SessionInfo, String> {
    let resp = http_request_tls(
        url,
        "GET",
        "/v1/session",
        token,
        pinned_fingerprint,
        None,
        &[],
    )?;
    if resp.status != 200 {
        return Err(format!(
            "GET /v1/session failed (HTTP {}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        ));
    }
    serde_json::from_slice(&resp.body).map_err(|e| format!("invalid session JSON: {e}"))
}

/// Query `/v1/buffers` over HTTPS.
pub fn fetch_buffer_list(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
) -> Result<Vec<BufferSummary>, String> {
    let resp = http_request_tls(
        url,
        "GET",
        "/v1/buffers",
        token,
        pinned_fingerprint,
        None,
        &[],
    )?;
    if resp.status != 200 {
        return Err(format!(
            "GET /v1/buffers failed (HTTP {}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        ));
    }
    serde_json::from_slice(&resp.body).map_err(|e| format!("invalid buffer list JSON: {e}"))
}

/// Fetch a ranged slice of a Hex/binary buffer from `/v1/buffers/{id}/bytes`.
pub fn fetch_buffer_bytes(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    buf_id: BufferId,
    offset: usize,
    len: usize,
) -> Result<(Vec<u8>, usize), String> {
    let path = format!("/v1/buffers/{buf_id}/bytes?offset={offset}&len={len}");
    let resp = http_request_tls(url, "GET", &path, token, pinned_fingerprint, None, &[])?;
    if resp.status != 200 {
        return Err(format!(
            "GET {path} failed (HTTP {}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        ));
    }
    let total = resp
        .header("X-Total-Length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(offset + resp.body.len());
    Ok((resp.body, total))
}

/// Fetch a content-addressed binary blob from `/v1/blobs/{sha256}` and verify its SHA-256 digest.
pub fn fetch_blob(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    sha256: &str,
) -> Result<Vec<u8>, String> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid blob sha256 digest".into());
    }
    let expected = sha256.to_ascii_lowercase();
    let path = format!("/v1/blobs/{expected}");
    let resp = http_request_tls(url, "GET", &path, token, pinned_fingerprint, None, &[])?;
    if resp.status != 200 {
        return Err(format!("GET {path} failed (HTTP {})", resp.status));
    }
    use sha2::Digest as _;
    let actual: String = sha2::Sha256::digest(&resp.body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual != expected {
        return Err(format!(
            "blob sha256 mismatch: expected {expected}, got {actual}"
        ));
    }
    Ok(resp.body)
}

/// Percent-encode a UTF-8 query parameter value per RFC 3986.
fn percent_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Upload file bytes to `/v1/uploads` over HTTPS and verify the host's reported
/// size and SHA-256 digest.
pub fn upload_file(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, String> {
    upload_file_impl(url, token, pinned_fingerprint, None, filename, bytes)
}

/// Upload an image attached to `buf_id` via `POST /v1/uploads?filename=...&buf_id=...`.
pub fn upload_buffer_image(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    buf_id: BufferId,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, String> {
    upload_file_impl(
        url,
        token,
        pinned_fingerprint,
        Some(buf_id),
        filename,
        bytes,
    )
}

fn upload_file_impl(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    buf_id: Option<BufferId>,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, String> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "file '{}' exceeds {} MiB upload limit",
            filename,
            MAX_UPLOAD_BYTES >> 20
        ));
    }
    let encoded_name = percent_encode_query_value(filename);
    let path = match buf_id {
        Some(id) => format!("/v1/uploads?filename={encoded_name}&buf_id={id}"),
        None => format!("/v1/uploads?filename={encoded_name}"),
    };
    let resp = http_request_tls_with_timeout(
        url,
        "POST",
        &path,
        token,
        pinned_fingerprint,
        Some("application/octet-stream"),
        bytes,
        Duration::from_secs(60),
    )?;
    if resp.status == 404 {
        return Err("host does not support file uploads (HTTP 404)".into());
    }
    if resp.status != 200 {
        let detail = serde_json::from_slice::<serde_json::Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| String::from_utf8_lossy(&resp.body).into_owned());
        return Err(format!("upload failed (HTTP {}): {detail}", resp.status));
    }
    let parsed: UploadResponse = serde_json::from_slice(&resp.body)
        .map_err(|e| format!("invalid upload response JSON: {e}"))?;
    use sha2::Digest as _;
    let expected: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if parsed.size != bytes.len() || parsed.sha256 != expected {
        return Err(format!(
            "upload integrity mismatch for '{filename}': expected {} bytes ({expected}), host reported {} bytes ({})",
            bytes.len(),
            parsed.size,
            parsed.sha256
        ));
    }
    Ok(parsed)
}

/// Establish a WebSocket connection over TLS to `/v1/multiplexer`.
fn connect_ws(
    cfg: &MultiplexerClientConfig,
) -> Result<WebSocket<StreamOwned<ClientConnection, TcpStream>>, String> {
    let ep = parse_endpoint(&cfg.url)?;
    if ep.is_plain {
        return Err("refusing cleartext WebSocket for multiplexer; use https://".into());
    }
    if cfg.client_name.contains(['\r', '\n']) {
        return Err("invalid client_name: contains CR/LF".into());
    }
    let stream = connect_tls(
        &ep,
        cfg.pinned_fingerprint.as_deref(),
        Duration::from_secs(10),
    )?;
    let host_header = ep.host_header();
    let uri = format!("wss://{host_header}{}/v1/multiplexer", ep.base_path);
    let mut headers: Vec<(&str, String)> = vec![("X-Macros-Client-Name", cfg.client_name.clone())];

    if let Some(tok) = cfg.token.as_deref().filter(|t| !t.is_empty()) {
        if tok.contains(['\r', '\n']) {
            return Err("invalid bearer token: contains CR/LF".into());
        }
        headers.push(("Authorization", format!("Bearer {tok}")));
    }
    let header_refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let ws_cfg = WsConfig {
        max_message_size: Some(MAX_EDIT_BYTES + (1 << 20)),
        max_frame_size: Some(MAX_EDIT_BYTES + (1 << 20)),
    };
    let mut ws = ws::client_with_config(&uri, &header_refs, stream, Some(ws_cfg))
        .map_err(|e| format!("WebSocket upgrade failed: {e}"))?;
    let _ = ws
        .get_mut()
        .sock
        .set_read_timeout(Some(Duration::from_millis(25)));
    let _ = ws
        .get_mut()
        .sock
        .set_write_timeout(Some(Duration::from_secs(10)));
    Ok(ws)
}

fn decode_ws_server_msg(msg: Message) -> Result<Option<ServerMsg>, String> {
    match msg {
        Message::Text(txt) => serde_json::from_str::<ServerMsg>(txt.as_str())
            .map(Some)
            .map_err(|e| format!("malformed ServerMsg JSON: {e}")),
        Message::Binary(bin) => {
            let (tag, _, payload) = decode_binary_frame(&bin)?;
            if tag == BIN_TAG_DEFLATE_JSON {
                let json = inflate_json_payload(payload, 32 * 1024 * 1024)?;
                serde_json::from_str::<ServerMsg>(&json)
                    .map(Some)
                    .map_err(|e| format!("malformed deflated ServerMsg JSON: {e}"))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

/// Send `ClientMsg::Hello` immediately and wait for `ServerMsg::Welcome` before
/// declaring the session connected (no `/v1/session` race or fake permissions).
fn complete_hello_handshake(
    ws: &mut WebSocket<StreamOwned<ClientConnection, TcpStream>>,
    client_name: &str,
    shutdown: &AtomicBool,
) -> Result<ServerMsg, String> {
    let hello = ClientMsg::Hello {
        protocol_min: super::PROTOCOL_MIN_VERSION,
        protocol_max: super::PROTOCOL_VERSION,
        client_name: client_name.to_string(),
        capabilities: vec!["deflate".to_string(), "tab_groups".to_string()],
    };
    let json = serde_json::to_string(&hello).map_err(|e| format!("serialize Hello: {e}"))?;
    ws.send(Message::Text(json))
        .map_err(|e| format!("send Hello: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if shutdown.load(Ordering::SeqCst) {
            return Err("closed".into());
        }
        match ws.read() {
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Close(_)) => return Err("server closed during Hello".into()),
            Ok(frame) => match decode_ws_server_msg(frame)? {
                Some(welcome @ ServerMsg::Welcome { .. }) => return Ok(welcome),
                Some(ServerMsg::Error { message, .. }) => {
                    return Err(format!("server rejected Hello: {message}"));
                }
                _ => {}
            },
            Err(WsError::Io(ref e))
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
            }
            Err(e) => return Err(format!("read Welcome failed: {e}")),
        }
    }
    Err("timed out waiting for server Welcome".into())
}

/// Returns `true` if a connection error is permanent (auth failure, TLS pin
/// mismatch, protocol version mismatch, or invalid URL) and should not retry.
fn is_fatal_connect_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("fingerprint mismatch")
        || lower.contains("certificate")
        || lower.contains("refusing cleartext")
        || lower.contains("server rejected hello")
}

/// Drain any stale outbound items queued while disconnected; returns `true` if
/// a `Shutdown` sentinel or channel disconnect was observed.
fn drain_stale_outbound(rx: &Receiver<OutboundItem>, shutdown: &AtomicBool) -> bool {
    loop {
        match rx.try_recv() {
            Ok(OutboundItem::Shutdown) => {
                shutdown.store(true, Ordering::SeqCst);
                return true;
            }
            Ok(_) => {}
            Err(TryRecvError::Empty) => return shutdown.load(Ordering::SeqCst),
            Err(TryRecvError::Disconnected) => {
                shutdown.store(true, Ordering::SeqCst);
                return true;
            }
        }
    }
}

/// Persistent client worker loop with exponential backoff reconnect.
fn run_client_loop<F>(
    cfg: MultiplexerClientConfig,
    rx: Receiver<OutboundItem>,
    shutdown: Arc<AtomicBool>,
    on_event: F,
) where
    F: Fn(MultiplexerClientEvent) + Send + 'static,
{
    let mut attempt: u32 = 0;

    while !shutdown.load(Ordering::SeqCst) {
        let mut ws = match connect_ws(&cfg) {
            Ok(ws) => ws,
            Err(err) => {
                if is_fatal_connect_error(&err) {
                    on_event(MultiplexerClientEvent::Disconnected {
                        alias: cfg.alias.clone(),
                        reason: err,
                    });
                    break;
                }
                attempt = attempt.saturating_add(1);
                on_event(MultiplexerClientEvent::Reconnecting {
                    alias: cfg.alias.clone(),
                    attempt,
                    reason: err,
                });
                if sleep_with_shutdown(&shutdown, backoff_delay(attempt)) {
                    break;
                }
                continue;
            }
        };

        let welcome = match complete_hello_handshake(&mut ws, &cfg.client_name, &shutdown) {
            Ok(w) => w,
            Err(err) => {
                let _ = ws.close();
                if shutdown.load(Ordering::SeqCst) {
                    on_event(MultiplexerClientEvent::Disconnected {
                        alias: cfg.alias.clone(),
                        reason: "closed".into(),
                    });
                    break;
                }
                if is_fatal_connect_error(&err) {
                    on_event(MultiplexerClientEvent::Disconnected {
                        alias: cfg.alias.clone(),
                        reason: err,
                    });
                    break;
                }
                attempt = attempt.saturating_add(1);
                on_event(MultiplexerClientEvent::Reconnecting {
                    alias: cfg.alias.clone(),
                    attempt,
                    reason: err,
                });
                if sleep_with_shutdown(&shutdown, backoff_delay(attempt)) {
                    break;
                }
                continue;
            }
        };

        let session = match &welcome {
            ServerMsg::Welcome {
                protocol,
                capabilities,
                session_id,
                host,
                cwd,
                policy,
                ..
            } => SessionInfo {
                protocol: *protocol,
                session_id: session_id.clone(),
                host: host.clone(),
                macros_version: env!("CARGO_PKG_VERSION").to_string(),
                cwd: cwd.clone(),
                capabilities: capabilities.clone(),
                buffer_count: 0,
                client_count: 1,
                peer_user: None,
                peer_node: None,
                permissions: policy.clone(),
            },
            _ => unreachable!(),
        };

        // Discard any stale edits/requests queued while disconnected before we
        // announce Connected (which triggers fresh Subscribe requests).
        if drain_stale_outbound(&rx, &shutdown) {
            let _ = ws.close();
            on_event(MultiplexerClientEvent::Disconnected {
                alias: cfg.alias.clone(),
                reason: "closed".into(),
            });
            break;
        }

        attempt = 0;
        on_event(MultiplexerClientEvent::ServerMsg {
            alias: cfg.alias.clone(),
            msg: welcome,
        });
        on_event(MultiplexerClientEvent::Connected {
            alias: cfg.alias.clone(),
            session,
        });

        if let Ok(json) = serde_json::to_string(&ClientMsg::ListBuffers) {
            let _ = ws.send(Message::Text(json));
        }

        let disconnect_reason = pump_ws(&cfg.alias, &mut ws, &rx, &shutdown, &on_event);
        let _ = ws.close();
        let _ = drain_stale_outbound(&rx, &shutdown);

        if shutdown.load(Ordering::SeqCst) {
            on_event(MultiplexerClientEvent::Disconnected {
                alias: cfg.alias.clone(),
                reason: "closed".into(),
            });
            break;
        }

        attempt = attempt.saturating_add(1);
        on_event(MultiplexerClientEvent::Reconnecting {
            alias: cfg.alias.clone(),
            attempt,
            reason: disconnect_reason,
        });
        if sleep_with_shutdown(&shutdown, backoff_delay(attempt)) {
            on_event(MultiplexerClientEvent::Disconnected {
                alias: cfg.alias.clone(),
                reason: "closed".into(),
            });
            break;
        }
    }
}

fn pump_ws<F>(
    alias: &str,
    ws: &mut WebSocket<StreamOwned<ClientConnection, TcpStream>>,
    rx: &Receiver<OutboundItem>,
    shutdown: &Arc<AtomicBool>,
    on_event: &F,
) -> String
where
    F: Fn(MultiplexerClientEvent),
{
    let mut last_ping = Instant::now();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return "closed".into();
        }
        if last_ping.elapsed() >= WS_PING_INTERVAL {
            if let Err(e) = ws.send(Message::Ping(Vec::new())) {
                return format!("ping error: {e}");
            }
            last_ping = Instant::now();
        }
        // Drain any queued outbound items before waiting on socket read.
        loop {
            match rx.try_recv() {
                Ok(OutboundItem::Shutdown) => {
                    shutdown.store(true, Ordering::SeqCst);
                    return "closed".into();
                }
                Ok(OutboundItem::Msg(msg)) => {
                    if let Ok(json) = serde_json::to_string(&msg)
                        && let Err(e) = ws.send(Message::Text(json))
                    {
                        return format!("send error: {e}");
                    }
                }
                Ok(OutboundItem::TermInput { buf_id, bytes }) => {
                    let frame = encode_binary_frame(BIN_TAG_TERM_INPUT, buf_id, &bytes);
                    if let Err(e) = ws.send(Message::Binary(frame)) {
                        return format!("send term input error: {e}");
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutdown.store(true, Ordering::SeqCst);
                    return "handle dropped".into();
                }
            }
        }

        match ws.read() {
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(payload)) => {
                let reason = payload
                    .as_deref()
                    .filter(|p| p.len() > 2)
                    .and_then(|p| std::str::from_utf8(&p[2..]).ok())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "server closed connection".into());
                return reason;
            }
            Ok(frame) => match decode_ws_server_msg(frame) {
                Ok(Some(msg)) => {
                    on_event(MultiplexerClientEvent::ServerMsg {
                        alias: alias.to_string(),
                        msg,
                    });
                }
                Ok(None) => {}
                Err(e) => return e,
            },
            Err(WsError::Io(ref e))
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                // Normal poll wakeup to flush outbound queue.
            }
            Err(e) => return format!("read error: {e}"),
        }
    }
}

fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(5);
    let ms = 500u64.saturating_mul(1u64 << shift).min(10_000);
    Duration::from_millis(ms)
}

fn sleep_with_shutdown(shutdown: &AtomicBool, total: Duration) -> bool {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total {
        if shutdown.load(Ordering::SeqCst) {
            return true;
        }
        let d = step.min(total - waited);
        thread::sleep(d);
        waited += d;
    }
    shutdown.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_parser_handles_https_wss_bare_and_ipv6() {
        let e1 = parse_endpoint("https://workstation.tail.ts.net").unwrap();
        assert_eq!(e1.host, "workstation.tail.ts.net");
        assert_eq!(e1.port, 443);

        let e2 = parse_endpoint("https://127.0.0.1:7433/").unwrap();
        assert_eq!(e2.host, "127.0.0.1");
        assert_eq!(e2.port, 7433);

        let e3 = parse_endpoint("workstation.tail.ts.net:8443").unwrap();
        assert_eq!(e3.host, "workstation.tail.ts.net");
        assert_eq!(e3.port, 8443);

        let e4 = parse_endpoint("https://[::1]:7433").unwrap();
        assert_eq!(e4.host, "::1");
        assert_eq!(e4.port, 7433);

        assert_eq!(
            normalize_base_url("workstation.tail.ts.net").unwrap(),
            "https://workstation.tail.ts.net"
        );
    }

    #[test]
    fn backoff_caps_at_ten_seconds() {
        assert_eq!(backoff_delay(1), Duration::from_millis(500));
        assert_eq!(backoff_delay(2), Duration::from_millis(1000));
        assert_eq!(backoff_delay(3), Duration::from_millis(2000));
        assert_eq!(backoff_delay(6), Duration::from_secs(10));
        assert_eq!(backoff_delay(20), Duration::from_secs(10));
    }
}
