//! Pure-Rust blocking networking library: HTTP/1.1 client, RFC 6455 WebSocket
//! client & server, TCP/TLS/UDP socket primitives, and DNS resolver.
//!
//! All TLS connections share a single `rustls` (`ring`) crypto provider
//! ([`crypto_provider`]) and system root certificates via
//! `rustls-native-certs`.
//!
//! # Modules
//!
//! - [`http`]: Blocking HTTP/1.1 client (`http://` and `https://`) with
//!   arbitrary verbs, custom headers, redirects, streaming chunked /
//!   `Content-Length` / EOF bodies, and transparent `gzip` decompression.
//! - [`ws`]: Pure-Rust RFC 6455 WebSocket client/server handshake and framing
//!   over any `Read + Write` stream.
//! - [`transport`]: Blocking TCP/TLS/UDP socket wrappers, connection handle
//!   tables, and `rustls` TLS client configuration.
//! - [`dns`]: Minimal UDP DNS resolver (`A`, `AAAA`, `MX`, `TXT`, `SRV`,
//!   `CNAME`, `NS`) and `/etc/resolv.conf` parser.
//!
//! # Quick start
//!
//! ```rust
//! use net::{HttpAgent, parse_url, ws};
//!
//! let parsed = parse_url("https://example.com:8443/api?v=1").unwrap();
//! assert_eq!(parsed.host, "example.com");
//! assert_eq!(parsed.port, 8443);
//! assert!(parsed.is_tls());
//!
//! // RFC 6455 Sec-WebSocket-Accept derivation:
//! assert_eq!(
//!     ws::derive_accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
//!     "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
//! );
//!
//! // Configure an HTTP agent with sensible defaults:
//! let agent = HttpAgent::default();
//! assert_eq!(agent.max_redirects, 10);
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

pub mod dns;
pub mod http;
pub mod transport;
pub mod ws;

pub use rustls;

pub use dns::{dns_resolve_impl, parse_resolv_conf_nameservers};
pub use http::{HttpAgent, HttpResponse, ParsedUrl, parse_url};
pub use transport::{
    CONNS, Conn, Handles, LISTENERS, Sock, UDP, last_error, or_report, set_last_error,
    socket_recv_bytes_impl, socket_recv_line_impl, socket_send_impl, tcp_connect_for_async,
    tcp_connect_impl, tls_client_config, tls_wrap,
};
pub use ws::{Message, Role, WebSocket, WsConfig, WsError};

/// Common types and helpers for working with `net`.
pub mod prelude {
    pub use crate::http::{HttpAgent, HttpResponse, ParsedUrl, parse_url};
    pub use crate::transport::{Sock, tcp_connect_impl, tls_wrap};
    pub use crate::ws::{Message, Role, WebSocket, WsConfig, WsError};
    pub use crate::{SockCmd, crypto_provider, download_agent, http_agent};
}

/// Lowercase hex encoding (used for binary-safe async socket / full-HTTP payloads).
fn hex_encode(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Read lines from `reader`, stripping trailing `\n` / `\r\n` and lossily
/// decoding non-UTF-8 bytes instead of terminating early on invalid UTF-8.
fn lossy_lines<R: BufRead>(mut reader: R) -> impl Iterator<Item = String> {
    let mut buf = Vec::new();
    std::iter::from_fn(move || {
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => return None,
                Ok(_) => {
                    if buf.last() == Some(&b'\n') {
                        buf.pop();
                        if buf.last() == Some(&b'\r') {
                            buf.pop();
                        }
                    }
                    return Some(String::from_utf8_lossy(&buf).into_owned());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    })
}

/// Drain all currently queued outbound commands before blocking on the next
/// read. Returns `false` if a `Close` arrived, the channel disconnected, or
/// `on_cmd` returned `false`.
fn drain_commands(cmd_rx: &Receiver<SockCmd>, mut on_cmd: impl FnMut(SockCmd) -> bool) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(SockCmd::Send(bytes)) => {
                if !on_cmd(SockCmd::Send(bytes)) {
                    return false;
                }
            }
            Ok(SockCmd::Close) | Err(TryRecvError::Disconnected) => {
                let _ = on_cmd(SockCmd::Close);
                return false;
            }
            Err(TryRecvError::Empty) => return true,
        }
    }
}

/// Read timeout of a socket / WebSocket poll loop, so it services its command
/// channel between inbound data.
const POLL_TIMEOUT: Duration = Duration::from_millis(150);

/// A command sent from the engine thread to an async socket / WebSocket worker.
pub enum SockCmd {
    /// Bytes (raw for a socket; a text message's UTF-8 for a WebSocket) to send.
    Send(Vec<u8>),
    /// Stop the worker and drop the connection.
    Close,
}

/// Drive an async socket worker (`socket-connect-async`): connect (TLS when
/// `tls`), then poll — drain outbound commands, then read with a short
/// timeout, handing each inbound chunk, hex-encoded, to `emit` (which returns
/// `false` once nobody's listening). Returns when the peer closes, the
/// connection errors, or a `Close` arrives; `Err` only for a failed connect or
/// TLS handshake.
pub fn socket_run(
    host: &str,
    port: u16,
    tls: bool,
    cmd_rx: &Receiver<SockCmd>,
    mut emit: impl FnMut(String) -> bool,
) -> Result<(), String> {
    // Connect (poll timeout short so the command channel stays responsive).
    let tcp = tcp_connect_for_async(host, port)?;
    let mut sock = if tls {
        let mut s = tls_wrap(tcp, host)?;
        // Drive the TLS handshake to completion under the connect helper's
        // default (30s) read timeout. Without this the handshake would run
        // lazily on the first send/recv under the 150ms poll timeout below and
        // a server slower than that would fail spuriously.
        s.conn
            .complete_io(&mut s.sock)
            .map_err(|e| format!("tls handshake: {e}"))?;
        Sock::Tls(Box::new(s))
    } else {
        Sock::Plain(tcp)
    };
    // Now drop to a short read timeout so the poll loop can service the
    // command channel between inbound chunks.
    let _ = sock.tcp().set_read_timeout(Some(POLL_TIMEOUT));
    let mut buf = [0u8; 16384];
    loop {
        if !drain_commands(cmd_rx, |cmd| match cmd {
            SockCmd::Send(bytes) => {
                sock.write_all(&bytes).is_ok() && {
                    let _ = sock.flush();
                    true
                }
            }
            SockCmd::Close => false,
        }) {
            break;
        }
        match sock.read(&mut buf) {
            Ok(0) => break, // peer closed
            Ok(n) => {
                if !emit(hex_encode(&buf[..n])) {
                    break;
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    Ok(())
}

/// Drive a WebSocket worker: connect the TCP/TLS stream, run our RFC 6455
/// handshake over our own `Sock` (so no second TLS stack), then poll —
/// draining outbound text/close commands, then reading one frame with a short
/// timeout and handing text (and binary-as-text) frames to `emit` (which
/// returns `false` once nobody's listening). Returns when the socket closes or
/// errors; `Err` only for a failed connect or handshake.
pub fn ws_run(
    url: &str,
    cmd_rx: &Receiver<SockCmd>,
    mut emit: impl FnMut(String) -> bool,
) -> Result<(), String> {
    use ws::{Message, WsError};
    let parsed = http::parse_url(url).map_err(|e| format!("bad ws url: {e}"))?;
    let tcp = tcp_connect_for_async(&parsed.host, parsed.port)?;
    let sock = if parsed.is_tls() {
        Sock::Tls(Box::new(tls_wrap(tcp, &parsed.host)?))
    } else {
        Sock::Plain(tcp)
    };
    // The handshake runs under the connect helper's default (30s) read timeout.
    let mut ws =
        ws::client_with_config(url, &[], sock, None).map_err(|e| format!("ws handshake: {e}"))?;
    // NOW drop to a short read timeout so the poll loop can service the
    // command channel between inbound frames.
    let _ = ws.get_ref().tcp().set_read_timeout(Some(POLL_TIMEOUT));

    loop {
        if !drain_commands(cmd_rx, |cmd| match cmd {
            SockCmd::Send(bytes) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                ws.send(Message::Text(text)).is_ok()
            }
            SockCmd::Close => {
                let _ = ws.close();
                false
            }
        }) {
            break;
        }
        // One inbound frame (read timeout surfaces as a WouldBlock/TimedOut IO error).
        match ws.read() {
            Ok(Message::Text(t)) => {
                if !emit(t) {
                    break;
                }
            }
            Ok(Message::Binary(b)) => {
                if !emit(String::from_utf8_lossy(&b).into_owned()) {
                    break;
                }
            }
            // `ws.read()` queues the Pong automatically on Ping; flush it out.
            Ok(Message::Ping(_)) => {
                let _ = ws.flush();
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(ref e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    Ok(())
}

/// The blocking half of `make-http-stream` (`Editor::http_stream`): POST `body` and hand each
/// response line to `emit` until it returns `false` (cancelled, or the receiver
/// is gone) or the body ends. A 4xx/5xx status becomes one
/// `error: HTTP <code>: <body>` line — relaying the API's own error JSON (e.g. a
/// 401 from a bad key) into the transcript — and a transport failure one
/// `error: <e>` line.
pub fn http_stream_blocking(
    url: &str,
    headers: &[(String, String)],
    body: &str,
    mut emit: impl FnMut(String) -> bool,
) {
    match http_agent().request("POST", url, headers, body.as_bytes()) {
        // Only 4xx/5xx are errors.
        Ok(resp) if resp.status >= 400 => {
            let code = resp.status;
            let detail = resp.read_to_string().unwrap_or_default();
            emit(format!("error: HTTP {code}: {detail}"));
        }
        Ok(resp) => {
            for l in lossy_lines(BufReader::new(resp.into_reader())) {
                if !emit(l) {
                    break;
                }
            }
        }
        Err(e) => {
            emit(format!("error: {e}"));
        }
    }
}

/// The blocking half of one-shot HTTP requests: send one request and render
/// the response as `"<status>\n<body>"` (or `"<status>\n<headers>\n\n<hex-body>"`
/// when `full` is `true`, status `0` on transport failure).
pub fn http_request_blocking(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: String,
    full: bool,
) -> String {
    let result = http_agent().request(method, url, headers, body.as_bytes());
    let render = |resp: http::HttpResponse| -> String {
        let status = resp.status;
        if full {
            let mut head = String::new();
            for (name, v) in &resp.headers {
                head.push_str(&format!("{name}: {v}\n"));
            }
            let bytes = resp.read_to_vec().unwrap_or_default();
            format!("{status}\n{head}\n{}", hex_encode(&bytes))
        } else {
            format!("{status}\n{}", resp.read_to_string().unwrap_or_default())
        }
    };
    match result {
        Ok(resp) => render(resp),
        // Transport failure (DNS, TLS, connect): status 0, error as body.
        Err(e) => {
            if full {
                format!("0\n\n{}", hex_encode(e.as_bytes()))
            } else {
                format!("0\n{e}")
            }
        }
    }
}

/// The rustls crypto provider for every TLS connection Macros makes: *ring*.
///
/// Only rustls's `ring` feature is enabled (see Cargo.toml). Each HTTP/TLS
/// connection gets this provider explicitly rather than relying on a
/// process-wide default.
#[allow(deprecated)] // ring provider: avoids C/CMake aws-lc-rs build
pub fn crypto_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<std::sync::Arc<rustls::crypto::CryptoProvider>> =
        std::sync::OnceLock::new();
    PROVIDER
        .get_or_init(|| std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

/// The agent behind `http-request` / `make-http-stream`. No read timeout: a
/// model stream can pause between tokens; a connect timeout still bounds the
/// initial handshake. Non-2xx statuses come back as ordinary responses (not
/// `Err`) so callers can relay the server's own error body, and any verb
/// (`PROPFIND`, …) is accepted.
pub fn http_agent() -> http::HttpAgent {
    http::HttpAgent {
        connect_timeout: Duration::from_secs(15),
        response_head_timeout: None,
        user_agent: Some(format!("Macros/{}", env!("CARGO_PKG_VERSION"))),
        http_status_as_error: false,
        max_redirects: 10,
    }
}

/// The agent for update checks and downloads, sending `user_agent`.
pub fn download_agent(user_agent: &str) -> http::HttpAgent {
    http::HttpAgent {
        connect_timeout: Duration::from_secs(10),
        response_head_timeout: Some(Duration::from_secs(60)),
        user_agent: Some(user_agent.to_string()),
        http_status_as_error: true,
        max_redirects: 10,
    }
}

#[cfg(test)]
mod http_tests {
    use super::{http_request_blocking, http_stream_blocking};
    use std::io::{BufRead, BufReader, Read, Write};

    /// What the one-shot server saw: method, request target, body.
    type Seen = (String, String, String);

    /// Serve exactly one request on a fresh port with the raw `response`, and
    /// hand back what the client sent. Returns the base URL and a join handle.
    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<Seen>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let handle = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            conn.write_all(response.as_bytes()).unwrap();
            conn.flush().unwrap();
            (method, target, String::from_utf8(body).unwrap())
        });
        (url, handle)
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    #[test]
    fn non_2xx_relays_status_and_body() {
        let (url, server) = serve_once(
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 11\r\nConnection: close\r\n\r\nbad api key",
        );
        let got = http_request_blocking("GET", &url, &[], String::new(), false);
        assert_eq!(got, "401\nbad api key");
        server.join().unwrap();
    }

    #[test]
    fn body_is_sent_with_every_verb() {
        // Verbs ureq 3 treats as body-less by default must still carry a body
        // when the caller gives one (ureq 2 sent it; APIs rely on DELETE/GET
        // with a JSON body), and non-standard verbs must be accepted.
        for verb in [
            "GET", "DELETE", "OPTIONS", "POST", "PUT", "PATCH", "PROPFIND",
        ] {
            let (url, server) = serve_once(OK);
            let got = http_request_blocking(
                verb,
                &format!("{url}/x?y=1"),
                &[("Content-Type".into(), "application/json".into())],
                "{\"k\":1}".into(),
                false,
            );
            assert_eq!(got, "200\nok", "{verb}");
            let (method, target, body) = server.join().unwrap();
            assert_eq!(method, verb);
            assert_eq!(target, "/x?y=1", "{verb}");
            assert_eq!(body, "{\"k\":1}", "{verb} body not sent");
        }
    }

    #[test]
    fn empty_body_sends_none() {
        let (url, server) = serve_once(OK);
        assert_eq!(
            http_request_blocking("DELETE", &url, &[], String::new(), false),
            "200\nok"
        );
        assert_eq!(server.join().unwrap().2, "");
    }

    #[test]
    fn full_mode_lists_every_header_and_hex_body() {
        let (url, server) = serve_once(
            "HTTP/1.1 201 Created\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi",
        );
        let got = http_request_blocking("POST", &url, &[], "x".into(), true);
        let (head, body) = got.rsplit_once("\n\n").unwrap();
        assert!(head.starts_with("201\n"), "{got}");
        assert!(head.contains("set-cookie: a=1"), "{got}");
        assert!(head.contains("set-cookie: b=2"), "{got}");
        assert_eq!(body, super::hex_encode("hi"));
        server.join().unwrap();
    }

    #[test]
    fn transport_failure_is_status_zero() {
        // Bind then drop: nothing is listening on the port.
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let got = http_request_blocking(
            "GET",
            &format!("http://127.0.0.1:{port}/"),
            &[],
            String::new(),
            false,
        );
        assert!(got.starts_with("0\n"), "{got}");
    }

    fn stream(url: &str, stop_after: usize) -> Vec<String> {
        let mut lines = Vec::new();
        http_stream_blocking(url, &[], "{\"q\":1}", |l| {
            lines.push(l);
            lines.len() < stop_after
        });
        lines
    }

    #[test]
    fn stream_posts_body_and_emits_each_line() {
        let (url, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\na\nb\r\nc\n",
        );
        assert_eq!(stream(&url, usize::MAX), ["a", "b", "c"]);
        let (method, _, body) = server.join().unwrap();
        assert_eq!((method.as_str(), body.as_str()), ("POST", "{\"q\":1}"));
    }

    #[test]
    fn stream_stops_when_emit_returns_false() {
        let (url, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\na\nb\nc\n",
        );
        assert_eq!(stream(&url, 1), ["a"]);
        server.join().unwrap();
    }

    #[test]
    fn stream_reports_4xx_5xx_but_not_3xx_as_errors() {
        let (url, server) = serve_once(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
        );
        assert_eq!(stream(&url, usize::MAX), ["error: HTTP 500: boom"]);
        server.join().unwrap();

        // ureq 2 surfaced only >= 400 as `Error::Status`; a 304 is not an error.
        let (url, server) = serve_once("HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
        assert_eq!(stream(&url, usize::MAX), Vec::<String>::new());
        server.join().unwrap();
    }
}
