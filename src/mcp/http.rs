//! Minimal HTTP/1.1 transport and bearer-token authentication for the MCP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Instant;

use serde_json::Value;

use super::tools::handle_message;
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

/// The body, per `Content-Length`; an `Err` is the HTTP status to answer.
fn read_body(req: &Request, mut reader: Body) -> Result<Vec<u8>, &'static str> {
    if req.header("transfer-encoding").is_some() {
        return Err("501 Not Implemented"); // no chunked bodies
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
    match reply {
        Some(body) => respond(stream, "200 OK", &[], &body.to_string()),
        // Notifications and responses get no body.
        None => respond(stream, "202 Accepted", &[], ""),
    }
}
