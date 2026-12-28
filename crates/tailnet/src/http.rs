//! Shared bounded HTTP/1.1 client, multi-address TCP/TLS dialer, endpoint
//! parser, and retrying frame-reader utilities.
//!
//! Centralizes stream dialing (`MaybeTlsStream`), IPv6-safe `Host` formatting,
//! bounded header/body reads, chunked transfer decoding, and exact `HTTP 101`
//! upgrade header parsing used by `control`, `acme`, `dataplane`, and callers.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};

use crate::tls::client_tls_config;

/// Maximum HTTP response body accepted by [`http1_request`] (16 MiB).
pub const MAX_HTTP_BODY: usize = 16 << 20;
/// Maximum HTTP response header block size (64 KiB).
pub const MAX_HTTP_HEAD: u64 = 64 << 10;

/// Parsed endpoint extracted from an `https://`, `http://`, `wss://`, `ws://`,
/// or bare `host[:port]` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEndpoint {
    pub host: String,
    pub port: u16,
    pub base_path: String,
    pub is_plain: bool,
}

impl ParsedEndpoint {
    /// Host formatted for HTTP `Host:` headers and URLs (bracketing IPv6 literals).
    pub fn host_bracketed(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// `Host:` header value, omitting default port (`80` for plain, `443` for TLS).
    pub fn host_header(&self) -> String {
        let host_part = self.host_bracketed();
        let is_default_port = if self.is_plain {
            self.port == 80
        } else {
            self.port == 443
        };
        if is_default_port {
            host_part
        } else {
            format!("{host_part}:{}", self.port)
        }
    }

    /// Derive a short human-readable alias for `host:name` buffer prefixes.
    /// Safe for IPv4, IPv6 (`::1` -> `ipv6-1`), and FQDNs (`macros-mbp.tail.ts.net` -> `macros-mbp`).
    pub fn default_alias(&self) -> String {
        if self.host.contains(':') {
            let clean: String = self
                .host
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            if clean.is_empty() {
                "remote".to_string()
            } else {
                format!("ipv6-{clean}")
            }
        } else if self.host.parse::<std::net::Ipv4Addr>().is_ok() {
            self.host.replace('.', "-")
        } else {
            let first = self.host.split('.').next().unwrap_or(&self.host);
            if first.is_empty() {
                "remote".to_string()
            } else {
                first.to_string()
            }
        }
    }
}

/// Parse `https://host:port`, `http://host:port`, `wss://host:port`, `ws://host:port`,
/// or bare `host:port` / `host`.
pub fn parse_endpoint(raw: &str) -> Result<ParsedEndpoint, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty host URL".into());
    }
    let (is_plain, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (false, r)
    } else if let Some(r) = trimmed.strip_prefix("wss://") {
        (false, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (true, r)
    } else {
        (false, trimmed)
    };
    let default_port = if is_plain { 80 } else { 443 };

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
            default_port
        };
        (host, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port in URL: {raw}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };

    if host.is_empty() {
        return Err(format!("empty hostname in URL: {raw}"));
    }
    Ok(ParsedEndpoint {
        host,
        port,
        base_path: path.to_string(),
        is_plain,
    })
}

/// Parse a URL preserving its exact request target path (including trailing `/`
/// and query string, needed by RFC 8555 ACME URLs).
pub fn parse_exact_url_path(raw: &str) -> Result<(ParsedEndpoint, String), String> {
    let ep = parse_endpoint(raw)?;
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("wss://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .unwrap_or(trimmed);
    let exact_path = match rest.find('/') {
        Some(idx) => rest[idx..].to_string(),
        None => "/".to_string(),
    };
    Ok((ep, exact_path))
}

/// Normalize a user-supplied URL to canonical `https://host[:port]`.
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let ep = parse_endpoint(raw)?;
    let host_part = ep.host_bracketed();
    if ep.port == 443 {
        Ok(format!("https://{host_part}{}", ep.base_path))
    } else {
        Ok(format!("https://{host_part}:{}{}", ep.port, ep.base_path))
    }
}

/// Derive a clean default short alias from any URL or authority string.
pub fn default_alias_for_url(raw: &str) -> String {
    parse_endpoint(raw)
        .map(|ep| ep.default_alias())
        .unwrap_or_else(|_| "remote".to_string())
}

/// Blocking byte stream that is either TLS-wrapped (`https://`) or plain TCP
/// (`http://` for local offline test mocks).
pub enum MaybeTlsStream {
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    Plain(TcpStream),
}

impl MaybeTlsStream {
    pub fn set_read_timeout(&self, dur: Option<Duration>) {
        match self {
            Self::Tls(s) => {
                let _ = s.sock.set_read_timeout(dur);
            }
            Self::Plain(s) => {
                let _ = s.set_read_timeout(dur);
            }
        }
    }

    pub fn set_write_timeout(&self, dur: Option<Duration>) {
        match self {
            Self::Tls(s) => {
                let _ = s.sock.set_write_timeout(dur);
            }
            Self::Plain(s) => {
                let _ = s.set_write_timeout(dur);
            }
        }
    }
}

impl Read for MaybeTlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.read(buf),
            Self::Plain(s) => s.read(buf),
        }
    }
}

impl Write for MaybeTlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.write(buf),
            Self::Plain(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tls(s) => s.flush(),
            Self::Plain(s) => s.flush(),
        }
    }
}

/// Dial TCP trying every resolved address (avoids IPv6-first failures on IPv4-only networks).
pub fn connect_tcp_multi(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {host}:{port}"));
    }
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(tcp) => {
                let _ = tcp.set_nodelay(true);
                let _ = tcp.set_read_timeout(Some(timeout));
                let _ = tcp.set_write_timeout(Some(timeout));
                return Ok(tcp);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(format!(
        "TCP connect to {host}:{port} failed: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

/// Open a TLS client connection to `ep` using WebPKI roots or a pinned SHA-256 fingerprint.
pub fn connect_tls(
    ep: &ParsedEndpoint,
    pinned_fingerprint: Option<&str>,
    timeout: Duration,
) -> Result<StreamOwned<ClientConnection, TcpStream>, String> {
    let tcp = connect_tcp_multi(&ep.host, ep.port, timeout)?;
    let tls_cfg = client_tls_config(pinned_fingerprint)?;
    let server_name = ServerName::try_from(ep.host.clone())
        .map_err(|e| format!("invalid TLS server name '{}': {e}", ep.host))?;
    let conn = ClientConnection::new(tls_cfg, server_name)
        .map_err(|e| format!("TLS client init failed: {e}"))?;
    let mut stream = StreamOwned::new(conn, tcp);
    while stream.conn.is_handshaking() {
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|e| format!("TLS handshake failed: {e}"))?;
    }
    Ok(stream)
}

/// Open either a TLS (`https://`) or plain TCP (`http://`) stream to `url`.
pub fn connect_endpoint(
    url: &str,
    pinned_fingerprint: Option<&str>,
    timeout: Duration,
) -> Result<(MaybeTlsStream, ParsedEndpoint), String> {
    let ep = parse_endpoint(url)?;
    if ep.is_plain {
        let tcp = connect_tcp_multi(&ep.host, ep.port, timeout)?;
        Ok((MaybeTlsStream::Plain(tcp), ep))
    } else {
        let tls = connect_tls(&ep, pinned_fingerprint, timeout)?;
        Ok((MaybeTlsStream::Tls(Box::new(tls)), ep))
    }
}

/// Read an HTTP header block byte-by-byte up to `\r\n\r\n` without over-reading
/// subsequent protocol bytes (used for HTTP 101 upgrades like TS2021 and DERP).
pub fn read_http_head_exact<R: Read>(r: &mut R, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < max_bytes {
        r.read_exact(&mut byte)
            .map_err(|e| format!("read HTTP response headers: {e}"))?;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            return String::from_utf8(buf).map_err(|e| format!("non-UTF8 HTTP headers: {e}"));
        }
    }
    Err(format!("HTTP response headers exceeded {max_bytes} bytes"))
}

/// Fill `buf` completely even when the underlying socket has a short read
/// timeout (retrying on `WouldBlock` / `TimedOut` / `Interrupted` until `timeout`).
pub fn read_exact_retrying<R: Read>(
    r: &mut R,
    mut buf: &mut [u8],
    timeout: Duration,
    label: &str,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    while !buf.is_empty() {
        match r.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("{label} mid-frame EOF"),
                ));
            }
            Ok(n) => {
                let tmp = buf;
                buf = &mut tmp[n..];
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Minimal HTTP/1.1 response returned by [`http1_request`].
#[derive(Debug, Clone)]
pub struct HttpResp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Execute a single bounded HTTP/1.1 request (`Connection: close`) over TLS or
/// plain TCP, with proper `HEAD`/`GET` framing, `Transfer-Encoding: chunked`
/// decoding, and strict header/body size limits.
#[allow(clippy::too_many_arguments)]
pub fn http1_request(
    url: &str,
    method: &str,
    path_override: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    pinned_fingerprint: Option<&str>,
    timeout: Duration,
    max_body: usize,
) -> Result<HttpResp, String> {
    let (ep, exact_path) = parse_exact_url_path(url)?;
    let target = match path_override {
        Some(p) => format!("{}{}", ep.base_path, p),
        None => exact_path,
    };
    let mut stream = if ep.is_plain {
        MaybeTlsStream::Plain(connect_tcp_multi(&ep.host, ep.port, timeout)?)
    } else {
        MaybeTlsStream::Tls(Box::new(connect_tls(&ep, pinned_fingerprint, timeout)?))
    };

    let host_header = ep.host_header();
    let mut req =
        format!("{method} {target} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n");
    let send_cl = !body.is_empty()
        || (!method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD"));
    if send_cl {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|_| {
            if !body.is_empty() {
                stream.write_all(body)?;
            }
            stream.flush()
        })
        .map_err(|e| format!("HTTP write failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    read_http_response(method, &mut reader, max_body)
}

/// Read and parse a single bounded HTTP/1.1 response from `reader`.
pub fn read_http_response<R: BufRead>(
    method: &str,
    reader: &mut R,
    max_body: usize,
) -> Result<HttpResp, String> {
    let mut status_line = String::new();
    let mut head_bytes = 0usize;
    let max_head = MAX_HTTP_HEAD as usize;
    head_bytes += reader
        .by_ref()
        .take((max_head + 1) as u64)
        .read_line(&mut status_line)
        .map_err(|e| format!("HTTP read status failed: {e}"))?;
    if head_bytes > max_head {
        return Err("HTTP status line exceeded header limit".into());
    }
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {}", status_line.trim()))?;

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        let rem = max_head.saturating_sub(head_bytes).saturating_add(1);
        let n = reader
            .by_ref()
            .take(rem as u64)
            .read_line(&mut line)
            .map_err(|e| format!("HTTP header read failed: {e}"))?;
        head_bytes = head_bytes.saturating_add(n);
        if head_bytes > max_head || headers.len() >= 128 {
            return Err("HTTP response headers exceeded limit".into());
        }
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    let cap = max_body.min(MAX_HTTP_BODY);
    let no_body = method.eq_ignore_ascii_case("HEAD") || status == 204 || status == 304;
    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let content_len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok());

    let mut resp_body = Vec::new();
    if no_body {
        // RFC 9110: HEAD, 204, and 304 responses carry no message body.
    } else if is_chunked {
        resp_body = read_chunked_body(reader, cap)?;
    } else if let Some(cl) = content_len {
        if cl > cap {
            return Err(format!(
                "HTTP response body ({cl} bytes) exceeds limit ({cap} bytes)"
            ));
        }
        resp_body.resize(cl, 0);
        reader
            .read_exact(&mut resp_body)
            .map_err(|e| format!("HTTP body read failed: {e}"))?;
    } else {
        let mut limited = reader.take(cap.saturating_add(1) as u64);
        limited
            .read_to_end(&mut resp_body)
            .map_err(|e| format!("HTTP body read failed: {e}"))?;
        if resp_body.len() > cap {
            return Err(format!("HTTP response body exceeded limit ({cap} bytes)"));
        }
    }

    Ok(HttpResp {
        status,
        headers,
        body: resp_body,
    })
}

fn read_chunked_body<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .by_ref()
            .take(1025)
            .read_line(&mut size_line)
            .map_err(|e| format!("read chunk size: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF in chunked body".into());
        }
        if n > 1024 {
            return Err("HTTP chunk size line too long".into());
        }
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid chunk size '{hex_part}'"))?;
        if chunk_len == 0 {
            // Drain trailer lines up to final CRLF (bounded to avoid OOM on malformed input).
            let mut trailer_bytes = 0u64;
            for _ in 0..64 {
                let mut trailer = String::new();
                let tn = reader
                    .by_ref()
                    .take(MAX_HTTP_HEAD + 1)
                    .read_line(&mut trailer)
                    .map_err(|e| format!("read chunk trailer: {e}"))?;
                trailer_bytes = trailer_bytes.saturating_add(tn as u64);
                if trailer_bytes > MAX_HTTP_HEAD {
                    return Err("HTTP chunk trailers exceeded header limit".into());
                }
                if tn == 0 || trailer == "\r\n" || trailer == "\n" {
                    return Ok(out);
                }
            }
            return Err("too many HTTP chunk trailer lines".into());
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(format!("chunked body exceeded limit ({max_bytes} bytes)"));
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|e| format!("read chunk payload: {e}"))?;
        // Consume trailing CRLF after chunk payload.
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|e| format!("read chunk terminator: {e}"))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_https_ipv6_and_default_aliases() {
        let ep_http = parse_endpoint("http://example.com/a/").unwrap();
        assert_eq!(ep_http.port, 80);
        assert!(ep_http.is_plain);
        assert_eq!(ep_http.host_header(), "example.com");

        let ep_v6 = parse_endpoint("https://[::1]:7820").unwrap();
        assert_eq!(ep_v6.host, "::1");
        assert_eq!(ep_v6.port, 7820);
        assert_eq!(ep_v6.host_header(), "[::1]:7820");
        assert_eq!(ep_v6.default_alias(), "ipv6-1");

        let ep_v4 = parse_endpoint("https://192.168.1.5:7820").unwrap();
        assert_eq!(ep_v4.default_alias(), "192-168-1-5");

        let (_, exact) = parse_exact_url_path("https://acme.test/dir/").unwrap();
        assert_eq!(exact, "/dir/");
    }

    #[test]
    fn decodes_chunked_body_and_enforces_limit() {
        let raw = b"5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        let mut r = BufReader::new(&raw[..]);
        let body = read_chunked_body(&mut r, 1024).unwrap();
        assert_eq!(body, b"hello world");

        let mut r2 = BufReader::new(&raw[..]);
        assert!(read_chunked_body(&mut r2, 8).is_err());
    }
}
