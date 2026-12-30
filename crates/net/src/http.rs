//! Blocking HTTP/1.1 client over Macros's own `TcpStream` + `rustls` (`ring`)
//! stack (replaces `ureq`).
//!
//! Supports `http://` and `https://`, arbitrary HTTP verbs with optional bodies,
//! custom headers, automatic redirect following (up to 10 hops), streaming
//! `Content-Length` / `Transfer-Encoding: chunked` / EOF bodies, and automatic
//! `Content-Encoding: gzip` decoding via `flate2`.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use super::transport::{Sock, tls_wrap};

/// Parsed URL components for HTTP(S) and WebSocket connections.
#[derive(Debug, Clone)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Value suitable for the HTTP `Host:` header (includes `:port` when non-default).
    pub host_header: String,
    /// Path and optional `?query`, always starting with `/`.
    pub target: String,
}

impl ParsedUrl {
    pub fn is_tls(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }
}

/// Parse an `http://`, `https://`, `ws://`, or `wss://` URL.
pub fn parse_url(raw: &str) -> Result<ParsedUrl, String> {
    let (scheme_raw, rest) = raw
        .split_once("://")
        .ok_or_else(|| format!("invalid url (missing scheme): {raw}"))?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" | "ws" => 80u16,
        "https" | "wss" => 443u16,
        _ => return Err(format!("unsupported url scheme: {scheme}")),
    };

    // Strip any fragment (`#...`).
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (authority, target) = match rest.find(['/', '?']) {
        Some(idx) if rest.as_bytes()[idx] == b'/' => (&rest[..idx], rest[idx..].to_string()),
        Some(idx) => (&rest[..idx], format!("/{}", &rest[idx..])),
        None => (rest, "/".to_string()),
    };

    // Strip optional userinfo (`user@host`).
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return Err(format!("url has no host: {raw}"));
    }

    let (host, port, host_header) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        // IPv6 literal `[::1]` or `[::1]:8080`.
        let close = after_bracket
            .find(']')
            .ok_or_else(|| format!("unclosed IPv6 bracket in url: {raw}"))?;
        let ipv6 = &after_bracket[..close];
        let rem = &after_bracket[close + 1..];
        let port = if let Some(p) = rem.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in url: {raw}"))?
        } else if rem.is_empty() {
            default_port
        } else {
            return Err(format!("invalid authority in url: {raw}"));
        };
        let hdr = if port == default_port {
            format!("[{ipv6}]")
        } else {
            format!("[{ipv6}]:{port}")
        };
        (ipv6.to_string(), port, hdr)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("invalid port in url: {raw}"))?;
        let hdr = if port == default_port {
            h.to_string()
        } else {
            format!("{h}:{port}")
        };
        (h.to_string(), port, hdr)
    } else {
        (host_port.to_string(), default_port, host_port.to_string())
    };

    Ok(ParsedUrl {
        scheme,
        host,
        port,
        host_header,
        target,
    })
}

/// Resolve a `Location` redirect header against the current URL.
pub fn resolve_redirect(base: &ParsedUrl, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.contains("://") {
        return Ok(loc.to_string());
    }
    if loc.starts_with("//") {
        return Ok(format!("{}:{loc}", base.scheme));
    }
    if loc.starts_with('/') {
        return Ok(format!("{}://{}{loc}", base.scheme, base.host_header));
    }
    let dir = match base
        .target
        .split_once('?')
        .map_or(base.target.as_str(), |(p, _)| p)
        .rfind('/')
    {
        Some(idx) => &base.target[..=idx],
        None => "/",
    };
    Ok(format!("{}://{}{dir}{loc}", base.scheme, base.host_header))
}

/// Configured blocking HTTP/1.1 client.
#[derive(Debug, Clone)]
pub struct HttpAgent {
    pub connect_timeout: Duration,
    /// Timeout applied while reading response headers (cleared before streaming the body
    /// when `body_read_timeout` is `None`).
    pub response_head_timeout: Option<Duration>,
    pub user_agent: Option<String>,
    pub http_status_as_error: bool,
    pub max_redirects: usize,
}

impl Default for HttpAgent {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(15),
            response_head_timeout: Some(Duration::from_secs(60)),
            user_agent: None,
            http_status_as_error: false,
            max_redirects: 10,
        }
    }
}

impl HttpAgent {
    pub fn post(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<HttpResponse, String> {
        self.request("POST", url, headers, body)
    }

    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<HttpResponse, String> {
        let mut current_method = method.to_string();
        let mut current_url = url.to_string();
        let mut current_body = body.to_vec();
        let mut current_headers = headers.to_vec();

        for hop in 0..=self.max_redirects {
            let parsed = parse_url(&current_url)?;
            let resp = self.send_once(&current_method, &parsed, &current_headers, &current_body)?;

            if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && hop < self.max_redirects
                && let Some(loc) = resp.header("location")
            {
                let next_url = resolve_redirect(&parsed, loc)?;
                let next_parsed = parse_url(&next_url)?;
                // Drop Authorization header on cross-origin redirects.
                if next_parsed.scheme != parsed.scheme
                    || !next_parsed.host.eq_ignore_ascii_case(&parsed.host)
                    || next_parsed.port != parsed.port
                {
                    current_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                }
                if resp.status == 303
                    || (matches!(resp.status, 301 | 302)
                        && current_method.eq_ignore_ascii_case("POST"))
                {
                    current_method = "GET".to_string();
                    current_body.clear();
                }
                current_url = next_url;
                continue;
            }

            if self.http_status_as_error && resp.status >= 400 {
                return Err(format!("HTTP status {}", resp.status));
            }
            return Ok(resp);
        }

        Err("too many HTTP redirects".to_string())
    }

    pub fn get(&self, url: &str) -> Result<HttpResponse, String> {
        self.request("GET", url, &[], &[])
    }

    fn send_once(
        &self,
        method: &str,
        parsed: &ParsedUrl,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<HttpResponse, String> {
        let addr = (parsed.host.as_str(), parsed.port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {}: {e}", parsed.host))?
            .next()
            .ok_or_else(|| format!("resolve {}: no addresses", parsed.host))?;

        let tcp = TcpStream::connect_timeout(&addr, self.connect_timeout)
            .map_err(|e| format!("connect {}:{}: {e}", parsed.host, parsed.port))?;
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(30)));
        let _ = tcp.set_read_timeout(self.response_head_timeout);

        let mut sock = if parsed.is_tls() {
            let mut tls = tls_wrap(tcp, &parsed.host)?;
            tls.conn
                .complete_io(&mut tls.sock)
                .map_err(|e| format!("tls handshake: {e}"))?;
            Sock::Tls(Box::new(tls))
        } else {
            Sock::Plain(tcp)
        };

        // Build HTTP/1.1 request head.
        let has_header = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        let mut req = format!("{method} {} HTTP/1.1\r\n", parsed.target);
        if !has_header("host") {
            req.push_str(&format!("Host: {}\r\n", parsed.host_header));
        }
        if !has_header("connection") {
            req.push_str("Connection: close\r\n");
        }
        if !has_header("accept-encoding") {
            req.push_str("Accept-Encoding: gzip\r\n");
        }
        if !has_header("user-agent")
            && let Some(ref ua) = self.user_agent
        {
            req.push_str(&format!("User-Agent: {ua}\r\n"));
        }
        if !body.is_empty() && !has_header("content-length") {
            req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        for (k, v) in headers {
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");

        sock.write_all(req.as_bytes())
            .map_err(|e| format!("write request: {e}"))?;
        if !body.is_empty() {
            sock.write_all(body)
                .map_err(|e| format!("write body: {e}"))?;
        }
        sock.flush().map_err(|e| format!("flush request: {e}"))?;

        // Read response status line + headers.
        let (head_str, leftover) = read_response_head(&mut sock)?;
        // Clear response-head timeout before streaming the body so long downloads / SSE
        // streams that pause between chunks are not aborted.
        let _ = sock.tcp().set_read_timeout(None);

        parse_response_from_head(method, &head_str, leftover, sock)
    }
}

/// Parse an HTTP/1.1 response (status line, headers, and streaming body) from
/// any `Read + Send + 'static` stream.
pub fn read_response<R: Read + Send + 'static>(
    method: &str,
    mut reader: R,
) -> Result<HttpResponse, String> {
    let (head_str, leftover) = read_response_head(&mut reader)?;
    parse_response_from_head(method, &head_str, leftover, reader)
}

fn parse_response_from_head<R: Read + Send + 'static>(
    method: &str,
    head_str: &str,
    leftover: Vec<u8>,
    inner: R,
) -> Result<HttpResponse, String> {
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().ok_or("empty HTTP response")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;

    let mut resp_headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }

    let is_chunked = resp_headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let is_gzip = resp_headers
        .iter()
        .any(|(k, v)| k == "content-encoding" && v.to_ascii_lowercase().contains("gzip"));
    let content_length = if is_chunked {
        None
    } else {
        resp_headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse::<u64>().ok())
    };

    let no_body = method.eq_ignore_ascii_case("HEAD")
        || (100..200).contains(&status)
        || status == 204
        || status == 304;

    let prefixed = PrefixedReader {
        prefix: leftover,
        pos: 0,
        inner,
    };

    let raw_body: Box<dyn Read + Send> = if no_body {
        Box::new(io::empty())
    } else if is_chunked {
        Box::new(ChunkedReader::new(prefixed))
    } else if let Some(len) = content_length {
        Box::new(prefixed.take(len))
    } else {
        Box::new(prefixed)
    };

    let reader: Box<dyn Read + Send> = if is_gzip && !no_body {
        Box::new(flate2::read::GzDecoder::new(raw_body))
    } else {
        raw_body
    };

    Ok(HttpResponse {
        status,
        headers: resp_headers,
        content_length: if is_gzip { None } else { content_length },
        reader,
    })
}

/// An HTTP/1.1 response with streaming body reader.
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub content_length: Option<u64>,
    reader: Box<dyn Read + Send>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn into_reader(self) -> Box<dyn Read + Send> {
        self.reader
    }

    pub fn read_to_vec(mut self) -> io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.reader.read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// Like [`read_to_vec`], but refuses bodies past `max` bytes so a hostile
    /// origin can't stream an unbounded response into memory.
    pub fn read_to_vec_capped(mut self, max: usize) -> io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        // Read one byte past the cap so an exactly-oversized body is detected
        // rather than silently truncated to `max`.
        (&mut self.reader)
            .take(max as u64 + 1)
            .read_to_end(&mut buf)?;
        if buf.len() > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response body exceeds the size limit",
            ));
        }
        Ok(buf)
    }

    pub fn read_to_string(self) -> io::Result<String> {
        let bytes = self.read_to_vec()?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn read_response_head<R: Read>(reader: &mut R) -> Result<(String, Vec<u8>), String> {
    const MAX_HEAD: usize = 128 * 1024;
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let leftover = buf[pos + 4..].to_vec();
            return Ok((head, leftover));
        }
        if buf.len() >= MAX_HEAD {
            return Err("HTTP response headers exceeded 128 KiB".to_string());
        }
        let n = reader
            .read(&mut tmp)
            .map_err(|e| format!("reading response headers: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading HTTP response headers".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

struct PrefixedReader<R> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
}

impl<R: Read> Read for PrefixedReader<R> {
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

/// Streaming RFC 9112 `Transfer-Encoding: chunked` body decoder.
struct ChunkedReader<R> {
    inner: R,
    remaining_in_chunk: usize,
    done: bool,
}

impl<R: Read> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining_in_chunk: 0,
            done: false,
        }
    }

    fn read_crlf_line(&mut self) -> io::Result<String> {
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        loop {
            let n = self.inner.read(&mut b)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF in chunked header",
                ));
            }
            line.push(b[0]);
            if line.ends_with(b"\r\n") {
                line.truncate(line.len() - 2);
                return Ok(String::from_utf8_lossy(&line).into_owned());
            }
            if line.len() > 8192 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk header line too long",
                ));
            }
        }
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining_in_chunk == 0 {
            let size_line = self.read_crlf_line()?;
            let hex_part = size_line
                .split_once(';')
                .map_or(size_line.as_str(), |(h, _)| h)
                .trim();
            let chunk_len = usize::from_str_radix(hex_part, 16).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid chunk size '{hex_part}'"),
                )
            })?;
            if chunk_len == 0 {
                // Consume trailing headers until empty CRLF line.
                while !self.read_crlf_line()?.is_empty() {}
                self.done = true;
                return Ok(0);
            }
            self.remaining_in_chunk = chunk_len;
        }

        let want = buf.len().min(self.remaining_in_chunk);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF inside chunked body",
            ));
        }
        self.remaining_in_chunk -= n;
        if self.remaining_in_chunk == 0 {
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_https_ws_ipv6_and_query() {
        let u = parse_url("https://example.com:8443/a/b?x=1#frag").unwrap();
        assert_eq!(u.scheme, "https");
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 8443);
        assert_eq!(u.host_header, "example.com:8443");
        assert_eq!(u.target, "/a/b?x=1");

        let v6 = parse_url("http://[::1]:9000/test").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 9000);
        assert_eq!(v6.host_header, "[::1]:9000");
        assert_eq!(v6.target, "/test");
    }

    #[test]
    fn chunked_and_gzip_responses_decode_cleanly() {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(b"hello compressed world").unwrap();
        let gz = enc.finish().unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut drain = [0u8; 1024];
            let _ = conn.read(&mut drain);
            let mut resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\n".to_vec();
            let mid = gz.len() / 2;
            resp.extend_from_slice(format!("{:x}\r\n", mid).as_bytes());
            resp.extend_from_slice(&gz[..mid]);
            resp.extend_from_slice(b"\r\n");
            resp.extend_from_slice(format!("{:x}\r\n", gz.len() - mid).as_bytes());
            resp.extend_from_slice(&gz[mid..]);
            resp.extend_from_slice(b"\r\n0\r\n\r\n");
            conn.write_all(&resp).unwrap();
        });

        let agent = HttpAgent {
            connect_timeout: Duration::from_secs(5),
            response_head_timeout: Some(Duration::from_secs(5)),
            user_agent: Some("test".into()),
            http_status_as_error: true,
            max_redirects: 5,
        };
        let body = agent
            .get(&format!("http://127.0.0.1:{port}/gz"))
            .unwrap()
            .read_to_string()
            .unwrap();
        assert_eq!(body, "hello compressed world");
        server.join().unwrap();
    }
}
