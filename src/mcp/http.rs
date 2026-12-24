//! Minimal HTTP/1.1 transport and bearer-token authentication for the MCP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Instant;

use serde_json::Value;

use super::tools::{handle_message, meta_protocol_version};
use super::*;
use crate::jsonrpc::error_response as rpc_error;

/// A parsed HTTP request head: method, path, lowercase header names. The
/// body is read separately, and only once the head has passed [`reject`].
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Reads from the socket against one wall-clock deadline for the whole
/// request, rather than a timeout that restarts with every byte received.
struct DeadlineReader {
    stream: TcpStream,
    until: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

type Body = std::io::Take<BufReader<DeadlineReader>>;

/// Read the request line and headers (at most [`MAX_HEAD`] bytes). Returns
/// the head and the reader positioned at the body.
fn read_head(stream: &TcpStream) -> Option<(Request, Body)> {
    let reader = DeadlineReader {
        stream: stream.try_clone().ok()?,
        until: Instant::now() + REQUEST_DEADLINE,
    };
    // `take` bounds every `read_line`: a line that never ends can't grow
    // without limit, it just runs out of budget.
    let mut reader = BufReader::new(reader).take(MAX_HEAD);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None; // EOF, or the head budget ran out
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if headers.len() > 100 {
            return None;
        }
        let (k, v) = trimmed.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    Some((
        Request {
            method,
            path,
            headers,
        },
        reader,
    ))
}

/// The body, per `Transfer-Encoding: chunked` or `Content-Length`; an `Err` is
/// the HTTP status to answer.
fn read_body(req: &Request, mut reader: Body) -> Result<Vec<u8>, &'static str> {
    if let Some(te) = req.header("transfer-encoding") {
        if te.trim().eq_ignore_ascii_case("chunked") {
            return read_chunked_body(reader);
        }
        return Err("501 Not Implemented");
    }
    let Some(len) = req.header("content-length") else {
        return Err("411 Length Required");
    };
    let len = len.parse::<usize>().map_err(|_| "400 Bad Request")?;
    if len > MAX_BODY {
        return Err("413 Content Too Large");
    }
    reader.set_limit(len as u64);
    let mut body = Vec::with_capacity(len);
    reader
        .read_to_end(&mut body)
        .map_err(|_| "400 Bad Request")?;
    if body.len() != len {
        return Err("400 Bad Request"); // the client hung up early
    }
    Ok(body)
}

/// Decode an HTTP/1.1 `Transfer-Encoding: chunked` request body, bounded by
/// [`MAX_BODY`] and [`REQUEST_DEADLINE`].
fn read_chunked_body(mut reader: Body) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        reader.set_limit(MAX_HEAD);
        if reader.read_line(&mut line).map_err(|_| "400 Bad Request")? == 0 {
            return Err("400 Bad Request");
        }
        let size_hex = line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| "400 Bad Request")?;
        if size == 0 {
            // Drain optional trailer headers up to the terminating empty line.
            for _ in 0..100 {
                line.clear();
                reader.set_limit(MAX_HEAD);
                if reader.read_line(&mut line).map_err(|_| "400 Bad Request")? == 0 {
                    return Err("400 Bad Request");
                }
                if line.trim_end_matches(['\r', '\n']).is_empty() {
                    return Ok(body);
                }
            }
            return Err("400 Bad Request");
        }
        if body.len().saturating_add(size) > MAX_BODY {
            return Err("413 Content Too Large");
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.set_limit(size as u64);
        reader
            .read_exact(&mut body[start..])
            .map_err(|_| "400 Bad Request")?;
        // Consume the trailing CRLF after chunk payload.
        let mut crlf = [0u8; 2];
        reader.set_limit(2);
        reader
            .read_exact(&mut crlf)
            .map_err(|_| "400 Bad Request")?;
        if crlf != *b"\r\n" {
            return Err("400 Bad Request");
        }
    }
}

fn respond(mut stream: &TcpStream, status: &str, extra_headers: &[&str], body: &str) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for h in extra_headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// Close a connection answered before its request was read in full (a
/// refused or malformed one). Closing a socket with unread bytes makes the
/// OS reset the connection, and a client still sending its body can then
/// lose the response just written. So half-close, and discard what the
/// client still sends for a moment, within a small byte and time budget so a
/// refused client can't hold the connection.
fn close_unread(mut stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let until = Instant::now() + LINGER;
    let mut left = MAX_HEAD as usize;
    let mut buf = [0u8; 8192];
    while left > 0 {
        let Some(wait) = until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            break;
        };
        if stream.set_read_timeout(Some(wait)).is_err() {
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => left = left.saturating_sub(n),
        }
    }
}

/// `localhost[:port]`, `127.0.0.1[:port]`, or `[::1][:port]`.
pub(super) fn is_local_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

use crate::util::constant_time_eq as token_matches;

/// Why an HTTP request is refused before it reaches the protocol, if it is.
fn reject(req: &Request, token: &str) -> Option<(&'static str, &'static str)> {
    if req.path != "/mcp" && req.path != "/" {
        return Some(("404 Not Found", ""));
    }
    if req.method != "POST" {
        // No server-initiated SSE stream; POST is the whole protocol here.
        return Some(("405 Method Not Allowed", "Allow: POST"));
    }
    if !req.header("host").is_some_and(is_local_host) {
        return Some(("403 Forbidden", ""));
    }
    if let Some(origin) = req.header("origin") {
        let host = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .unwrap_or("");
        if !is_local_host(host) {
            return Some(("403 Forbidden", ""));
        }
    }
    // The auth scheme name is case-insensitive (RFC 9110 §11.1).
    let bearer = req
        .header("authorization")
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t);
    if !bearer.is_some_and(|t| token_matches(t.trim(), token)) {
        return Some(("401 Unauthorized", "WWW-Authenticate: Bearer"));
    }
    None
}

pub(super) fn serve_connection(stream: TcpStream, token: &str, backend: &dyn Backend) {
    let stream = &stream;
    let Some((req, body_reader)) = read_head(stream) else {
        respond(stream, "400 Bad Request", &[], "");
        close_unread(stream);
        return;
    };
    // Authenticate on the head alone: nothing unauthenticated gets to make
    // us allocate or wait for a body.
    if let Some((status, header)) = reject(&req, token) {
        if status.starts_with("401") || status.starts_with("403") {
            backend.log(format!("refused request: {status}"));
        }
        let headers: Vec<&str> = if header.is_empty() {
            vec![]
        } else {
            vec![header]
        };
        respond(stream, status, &headers, "");
        close_unread(stream);
        return;
    }
    let body = match read_body(&req, body_reader) {
        Ok(body) => body,
        Err(status) => {
            respond(stream, status, &[], "");
            close_unread(stream);
            return;
        }
    };
    let message: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let body = rpc_error(Value::Null, -32700, &format!("parse error: {e}"));
            respond(stream, "400 Bad Request", &[], &body.to_string());
            return;
        }
    };

    // Per-request protocol version + routing header checks (MCP 2025-06-18 /
    // 2025-11-25 / 2026-07-28). When omitted, legacy clients still work.
    let req_id = message.get("id").cloned().unwrap_or(Value::Null);
    let hdr_ver = req
        .header("mcp-protocol-version")
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let body_ver = message.get("params").and_then(meta_protocol_version);

    if let Some(v) = hdr_ver
        && !is_supported_version(v)
    {
        let err = unsupported_version_error(req_id, v);
        respond(stream, "400 Bad Request", &[], &err.to_string());
        return;
    }
    if let (Some(hv), Some(bv)) = (hdr_ver, body_ver)
        && hv != bv
    {
        let err = rpc_error(
            req_id,
            -32600,
            "HeaderMismatch: MCP-Protocol-Version header does not match params._meta protocolVersion",
        );
        respond(stream, "400 Bad Request", &[], &err.to_string());
        return;
    }
    // Validate optional `Mcp-Method` routing header (2026-07-28) against single-request body.
    if let Some(hdr_method) = req
        .header("mcp-method")
        .map(str::trim)
        .filter(|m| !m.is_empty())
        && let Some(body_method) = message.get("method").and_then(Value::as_str)
        && hdr_method != body_method
    {
        let err = rpc_error(
            req_id,
            -32600,
            "HeaderMismatch: Mcp-Method header does not match JSON-RPC method",
        );
        respond(stream, "400 Bad Request", &[], &err.to_string());
        return;
    }

    // A batch (2025-03-26) is answered with an array of the responses.
    let reply = match &message {
        // JSON-RPC 2.0: an empty batch is answered with one Invalid Request
        // error, not an empty (202) reply.
        Value::Array(items) if items.is_empty() => Some(rpc_error(
            Value::Null,
            -32600,
            "invalid request: empty batch",
        )),
        Value::Array(items) => {
            let out: Vec<Value> = items
                .iter()
                .filter_map(|m| handle_message(m, backend))
                .collect();
            (!out.is_empty()).then(|| Value::Array(out))
        }
        _ => handle_message(&message, backend),
    };

    let version_header = hdr_ver
        .or(body_ver.filter(|v| is_supported_version(v)))
        .map(|v| format!("MCP-Protocol-Version: {v}"));
    let extra_headers: Vec<&str> = version_header.iter().map(String::as_str).collect();

    match reply {
        Some(body) => {
            let status = if body
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64)
                == Some(UNSUPPORTED_PROTOCOL_VERSION_CODE)
            {
                "400 Bad Request"
            } else {
                "200 OK"
            };
            respond(stream, status, &extra_headers, &body.to_string());
        }
        // Notifications and responses get no body.
        None => respond(stream, "202 Accepted", &extra_headers, ""),
    }
}
