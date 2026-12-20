//! Native HTTPS + WebSocket client for connecting to a Macros Buffer
//! Multiplexer (`MuxServer`) over `*.ts.net` (WebPKI) or local HTTPS (pinned
//! SHA-256 certificate fingerprint).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use tungstenite::http::Request;
use tungstenite::{Message, WebSocket};

use super::BufferId;
use super::config::PairUri;
use super::protocol::{
    BIN_TAG_DEFLATE_JSON, BIN_TAG_TERM_INPUT, BufferSummary, ClientMsg, PairExchangeRequest,
    PairExchangeResponse, ServerMsg, SessionInfo, decode_binary_frame, encode_binary_frame,
    inflate_json_payload,
};
use super::transport::local_https::client_tls_config;

/// Connection parameters for a remote Macros mux host.
#[derive(Debug, Clone)]
pub struct MuxClientConfig {
    /// Local short alias (used as `host:` prefix for remote buffers).
    pub alias: String,
    /// Base URL (`https://workstation.tail.ts.net` or `https://127.0.0.1:7433`).
    pub url: String,
    /// Optional bearer token (from pairing or static token config).
    pub token: Option<String>,
    /// Optional pinned leaf certificate SHA-256 hex fingerprint (for local HTTPS).
    pub pinned_fingerprint: Option<String>,
    /// Display name sent to the host (shown in `*mux*` connected clients).
    pub client_name: String,
}

/// Events emitted by [`MuxClientHandle`] to the foreground editor or CLI.
#[derive(Debug, Clone)]
pub enum MuxClientEvent {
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

/// Handle to a running background [`MuxClient`] connection with auto-reconnect.
#[derive(Clone)]
pub struct MuxClientHandle {
    cfg: MuxClientConfig,
    tx: Sender<OutboundItem>,
    shutdown: Arc<AtomicBool>,
}

impl MuxClientHandle {
    /// Spawn the background client thread and deliver events to `on_event`.
    pub fn spawn<F>(cfg: MuxClientConfig, on_event: F) -> Self
    where
        F: Fn(MuxClientEvent) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<OutboundItem>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let cfg_bg = cfg.clone();
        let shutdown_bg = shutdown.clone();

        let _ = thread::Builder::new()
            .name(format!("mux-client-{}", cfg.alias))
            .spawn(move || {
                run_client_loop(cfg_bg, rx, shutdown_bg, on_event);
            });

        Self { cfg, tx, shutdown }
    }

    pub fn config(&self) -> &MuxClientConfig {
        &self.cfg
    }

    /// Queue a JSON [`ClientMsg`] for transmission.
    pub fn send(&self, msg: ClientMsg) {
        let _ = self.tx.send(OutboundItem::Msg(msg));
    }

    /// Queue raw binary terminal keystrokes (`BIN_TAG_TERM_INPUT`).
    pub fn send_term_input(&self, buf_id: BufferId, bytes: Vec<u8>) {
        let _ = self.tx.send(OutboundItem::TermInput { buf_id, bytes });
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

    /// Close the connection and stop reconnecting.
    pub fn close(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.tx.send(OutboundItem::Shutdown);
    }
}

/// Parsed HTTPS endpoint `(host, port, base_path)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEndpoint {
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

/// Parse `https://host:port`, `wss://host:port`, or bare `host:port` / `host`.
pub fn parse_endpoint(raw: &str) -> Result<ParsedEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty host URL".into());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("wss://"))
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .unwrap_or(trimmed);

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(format!("missing host in URL: {raw}"));
    }

    // Handle bracketed IPv6 `[::1]:7433` or standard `host:port`.
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(format!("unclosed IPv6 bracket in URL: {raw}"));
        };
        let host = after_open[..close_idx].to_string();
        let tail = &after_open[close_idx + 1..];
        let port = if let Some(p_str) = tail.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port in URL: {raw}"))?
        } else {
            443
        };
        (host, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port in URL: {raw}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 443)
    };

    if host.is_empty() {
        return Err(format!("empty hostname in URL: {raw}"));
    }
    Ok(ParsedEndpoint {
        host,
        port,
        base_path: path.to_string(),
    })
}

/// Normalize a user-supplied URL to canonical `https://host[:port]`.
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let ep = parse_endpoint(raw)?;
    let host_part = if ep.host.contains(':') {
        format!("[{}]", ep.host)
    } else {
        ep.host
    };
    if ep.port == 443 {
        Ok(format!("https://{host_part}{}", ep.base_path))
    } else {
        Ok(format!("https://{host_part}:{}{}", ep.port, ep.base_path))
    }
}

/// Open a TLS stream to `ep` using WebPKI roots or a pinned SHA-256 fingerprint.
fn connect_tls(
    ep: &ParsedEndpoint,
    pinned_fingerprint: Option<&str>,
    timeout: Duration,
) -> Result<StreamOwned<ClientConnection, TcpStream>, String> {
    let addrs: Vec<_> = (ep.host.as_str(), ep.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {}:{}: {e}", ep.host, ep.port))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {}:{}", ep.host, ep.port));
    }

    let mut last_err = None;
    let mut tcp = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let tcp = tcp.ok_or_else(|| {
        format!(
            "TCP connect to {}:{} failed: {}",
            ep.host,
            ep.port,
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown error".into())
        )
    })?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));

    let tls_cfg = client_tls_config(pinned_fingerprint)?;
    let server_name = ServerName::try_from(ep.host.clone())
        .or_else(|_| ServerName::try_from("localhost".to_string()))
        .map_err(|e| format!("invalid TLS server name: {e}"))?;
    let conn = ClientConnection::new(tls_cfg, server_name)
        .map_err(|e| format!("TLS client init failed: {e}"))?;
    let mut stream = StreamOwned::new(conn, tcp);
    // Drive handshake explicitly so errors surface immediately.
    while stream.conn.is_handshaking() {
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|e| format!("TLS handshake failed: {e}"))?;
    }
    Ok(stream)
}

/// Minimal HTTP/1.1 response returned by [`http_request_tls`].
struct HttpResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Perform one HTTP/1.1 request over TLS (`Connection: close`).
fn http_request_tls(
    url: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<HttpResp, String> {
    let ep = parse_endpoint(url)?;
    let mut stream = connect_tls(&ep, pinned_fingerprint, Duration::from_secs(10))?;

    let full_path = format!("{}{}", ep.base_path, path);
    let host_header = if ep.port == 443 {
        ep.host.clone()
    } else {
        format!("{}:{}", ep.host, ep.port)
    };
    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(tok) = token.filter(|t| !t.is_empty()) {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(ct) = content_type {
        req.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("HTTPS write failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("HTTPS read status failed: {e}"))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {}", status_line.trim()))?;

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("HTTPS header read failed: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    let mut resp_body = Vec::new();
    if let Some(cl) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
    {
        resp_body.resize(cl, 0);
        reader
            .read_exact(&mut resp_body)
            .map_err(|e| format!("HTTPS body read failed: {e}"))?;
    } else {
        let _ = reader.read_to_end(&mut resp_body);
    }

    Ok(HttpResp {
        status,
        headers,
        body: resp_body,
    })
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

/// Fetch a content-addressed binary blob from `/v1/blobs/{sha256}`.
pub fn fetch_blob(
    url: &str,
    token: Option<&str>,
    pinned_fingerprint: Option<&str>,
    sha256: &str,
) -> Result<Vec<u8>, String> {
    let path = format!("/v1/blobs/{sha256}");
    let resp = http_request_tls(url, "GET", &path, token, pinned_fingerprint, None, &[])?;
    if resp.status != 200 {
        return Err(format!("GET {path} failed (HTTP {})", resp.status));
    }
    Ok(resp.body)
}

/// Establish a WebSocket connection over TLS to `/v1/mux`.
fn connect_ws(
    cfg: &MuxClientConfig,
) -> Result<WebSocket<StreamOwned<ClientConnection, TcpStream>>, String> {
    let ep = parse_endpoint(&cfg.url)?;
    let stream = connect_tls(
        &ep,
        cfg.pinned_fingerprint.as_deref(),
        Duration::from_secs(10),
    )?;
    let host_header = if ep.port == 443 {
        ep.host.clone()
    } else {
        format!("{}:{}", ep.host, ep.port)
    };
    let uri = format!("wss://{host_header}{}/v1/mux", ep.base_path);
    let mut builder = Request::builder()
        .uri(&uri)
        .header("Host", &host_header)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tungstenite::handshake::client::generate_key(),
        )
        .header("X-Macros-Client-Name", &cfg.client_name);

    if let Some(tok) = cfg.token.as_deref().filter(|t| !t.is_empty()) {
        builder = builder.header("Authorization", format!("Bearer {tok}"));
    }

    let req = builder
        .body(())
        .map_err(|e| format!("WS request build error: {e}"))?;

    let (mut ws, _resp) =
        tungstenite::client(req, stream).map_err(|e| format!("WebSocket upgrade failed: {e}"))?;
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

/// Persistent client worker loop with exponential backoff reconnect.
fn run_client_loop<F>(
    cfg: MuxClientConfig,
    rx: Receiver<OutboundItem>,
    shutdown: Arc<AtomicBool>,
    on_event: F,
) where
    F: Fn(MuxClientEvent) + Send + 'static,
{
    let mut attempt: u32 = 0;

    while !shutdown.load(Ordering::SeqCst) {
        // Connect WebSocket.
        let mut ws = match connect_ws(&cfg) {
            Ok(ws) => ws,
            Err(err) => {
                attempt = attempt.saturating_add(1);
                on_event(MuxClientEvent::Reconnecting {
                    alias: cfg.alias.clone(),
                    attempt,
                    reason: err,
                });
                if sleep_with_shutdown(&shutdown, &rx, backoff_delay(attempt)) {
                    break;
                }
                continue;
            }
        };

        // Fetch session info (best effort; synthesize minimal info on transient error).
        let session = fetch_session_info(
            &cfg.url,
            cfg.token.as_deref(),
            cfg.pinned_fingerprint.as_deref(),
        )
        .unwrap_or_else(|_| SessionInfo {
            protocol: super::PROTOCOL_VERSION,
            session_id: String::new(),
            host: cfg.alias.clone(),
            macros_version: env!("CARGO_PKG_VERSION").to_string(),
            cwd: String::new(),
            capabilities: Vec::new(),
            buffer_count: 0,
            client_count: 1,
            peer_user: None,
            peer_node: None,
            permissions: super::PeerPermissions::for_level(super::AccessLevel::Owner),
        });

        attempt = 0;
        on_event(MuxClientEvent::Connected {
            alias: cfg.alias.clone(),
            session,
        });

        // Send protocol handshake `Hello` first (required by MuxServer), then
        // immediately request `ListBuffers` so `list-buffers` populates right away.
        let hello = ClientMsg::Hello {
            protocol_min: super::PROTOCOL_MIN_VERSION,
            protocol_max: super::PROTOCOL_VERSION,
            client_name: cfg.client_name.clone(),
            capabilities: vec!["deflate".to_string()],
        };
        if let Ok(json) = serde_json::to_string(&hello) {
            let _ = ws.send(Message::Text(json.into()));
        }
        if let Ok(json) = serde_json::to_string(&ClientMsg::ListBuffers) {
            let _ = ws.send(Message::Text(json.into()));
        }

        // Pump outbound & inbound frames until error or shutdown.
        let disconnect_reason = pump_ws(&cfg.alias, &mut ws, &rx, &shutdown, &on_event);
        let _ = ws.close(None);

        if shutdown.load(Ordering::SeqCst) {
            on_event(MuxClientEvent::Disconnected {
                alias: cfg.alias.clone(),
                reason: "closed".into(),
            });
            break;
        }

        attempt = attempt.saturating_add(1);
        on_event(MuxClientEvent::Reconnecting {
            alias: cfg.alias.clone(),
            attempt,
            reason: disconnect_reason,
        });
        if sleep_with_shutdown(&shutdown, &rx, backoff_delay(attempt)) {
            on_event(MuxClientEvent::Disconnected {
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
    F: Fn(MuxClientEvent),
{
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return "closed".into();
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
                        && let Err(e) = ws.send(Message::Text(json.into()))
                    {
                        return format!("send error: {e}");
                    }
                }
                Ok(OutboundItem::TermInput { buf_id, bytes }) => {
                    let frame = encode_binary_frame(BIN_TAG_TERM_INPUT, buf_id, &bytes);
                    if let Err(e) = ws.send(Message::Binary(frame.into())) {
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
            Ok(Message::Text(txt)) => {
                if let Ok(msg) = serde_json::from_str::<ServerMsg>(txt.as_str()) {
                    on_event(MuxClientEvent::ServerMsg {
                        alias: alias.to_string(),
                        msg,
                    });
                }
            }
            Ok(Message::Binary(bin)) => {
                if let Ok((BIN_TAG_DEFLATE_JSON, _, payload)) = decode_binary_frame(&bin)
                    && let Ok(json) = inflate_json_payload(payload, 32 * 1024 * 1024)
                    && let Ok(msg) = serde_json::from_str::<ServerMsg>(&json)
                {
                    on_event(MuxClientEvent::ServerMsg {
                        alias: alias.to_string(),
                        msg,
                    });
                }
            }
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
            Ok(Message::Close(frame)) => {
                let reason = frame
                    .map(|f| f.reason.to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "server closed connection".into());
                return reason;
            }
            Err(tungstenite::Error::Io(ref e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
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

fn sleep_with_shutdown(
    shutdown: &AtomicBool,
    rx: &Receiver<OutboundItem>,
    total: Duration,
) -> bool {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total {
        if shutdown.load(Ordering::SeqCst) {
            return true;
        }
        if matches!(
            rx.try_recv(),
            Ok(OutboundItem::Shutdown) | Err(TryRecvError::Disconnected)
        ) {
            shutdown.store(true, Ordering::SeqCst);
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
