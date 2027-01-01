//! HTTP/1.1 router, bearer-token/pairing authentication, file upload staging,
//! and RFC 6455 WebSocket upgrade handshake for [`super::MultiplexerServer`].

use super::ws_session::serve_websocket;
use super::*;

struct ParsedHead {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    leftover: Vec<u8>,
}

fn read_http_head(stream: &mut dyn MultiplexerStream) -> io::Result<ParsedHead> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header deadline exceeded",
            ));
        };
        let _ = stream.set_read_timeout(Some(rem));
        if buf.len() as u64 > MAX_HTTP_HEAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "eof before header",
            ));
        }
        let scan_from = buf.len().saturating_sub(3);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
            break scan_from + pos + 4;
        }
    };
    let head_bytes = &buf[..head_end];
    let leftover = buf[head_end..].to_vec();
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 HTTP header"))?;
    let mut lines = head_str.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?
        .to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(ParsedHead {
        method,
        target,
        headers,
        leftover,
    })
}

fn read_body(
    stream: &mut dyn MultiplexerStream,
    head: &ParsedHead,
    max_body: usize,
) -> io::Result<Vec<u8>> {
    read_body_with_timeout(stream, head, max_body, Duration::from_secs(15))
}

fn read_body_with_timeout(
    stream: &mut dyn MultiplexerStream,
    head: &ParsedHead,
    max_body: usize,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let content_len: usize = match head.headers.get("content-length") {
        None => 0,
        Some(s) => s
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed Content-Length"))?,
    };
    if content_len > max_body {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let deadline = Instant::now() + timeout;
    let mut body = Vec::with_capacity(content_len.min(64 * 1024));
    let take_left = head.leftover.len().min(content_len);
    body.extend_from_slice(&head.leftover[..take_left]);
    let mut tmp = [0u8; 16384];
    while body.len() < content_len {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP body deadline exceeded",
            ));
        };
        let _ = stream.set_read_timeout(Some(rem));
        let want = (content_len - body.len()).min(tmp.len());
        let n = stream.read(&mut tmp[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated body",
            ));
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Ok(body)
}

/// Decode a percent-encoded UTF-8 query parameter value (leaving `+` literal).
pub(crate) fn percent_decode_utf8(raw: &str) -> String {
    crate::util::percent_decode_lossy(raw)
}

/// Sanitize a client-supplied filename so it can be safely created as a single
/// path component inside a fresh staging directory on any OS.
pub(crate) fn sanitize_upload_filename(raw: &str) -> String {
    const MAX_LEN: usize = 120;
    let base = raw
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("upload");
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() {
            continue;
        }
        if matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "upload".into();
    }
    if trimmed.len() <= MAX_LEN {
        return trimmed.to_string();
    }
    // Truncate on a UTF-8 char boundary while preserving a short file extension.
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 24
    {
        let budget = MAX_LEN.saturating_sub(ext.len() + 1);
        let cut = truncate_utf8_boundary(stem, budget).trim_end_matches(['.', ' ']);
        if !cut.is_empty() {
            return format!("{cut}.{ext}");
        }
    }
    let cut = truncate_utf8_boundary(trimmed, MAX_LEN).trim_end_matches(['.', ' ']);
    if cut.is_empty() || cut == "." || cut == ".." {
        "upload".into()
    } else {
        cut.to_string()
    }
}

fn truncate_utf8_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Stage uploaded file bytes under `uploads_root/<random_hex>/<sanitized_filename>`
/// with restrictive `0700` directory and `0600` file permissions.
pub fn stage_upload_in_dir(
    uploads_root: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<UploadResponse, (ErrorCode, String)> {
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err((
            ErrorCode::PayloadTooLarge,
            format!("upload exceeds {} byte limit", MAX_UPLOAD_BYTES),
        ));
    }
    std::fs::create_dir_all(uploads_root).map_err(|e| {
        (
            ErrorCode::Internal,
            format!("create uploads dir {}: {e}", uploads_root.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(uploads_root, std::fs::Permissions::from_mode(0o700));
    }
    let nonce = random_hex(16).map_err(|e| (ErrorCode::Internal, e))?;
    let safe_name = sanitize_upload_filename(filename);
    let target = uploads_root.join(&nonce).join(&safe_name);
    write_bytes_atomic_private(&target, bytes).map_err(|e| (ErrorCode::Internal, e))?;
    let sha256: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let final_path = std::fs::canonicalize(&target).unwrap_or(target);
    let path_str = final_path.to_string_lossy().into_owned();
    Ok(UploadResponse {
        markdown_src: Some(path_str.clone()),
        path: path_str,
        size: bytes.len(),
        sha256,
        staged: true,
    })
}

fn write_http_response(
    stream: &mut dyn MultiplexerStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn bearer_from_headers(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
}

fn parse_byte_range(header: Option<&str>, max_len: usize) -> (usize, usize) {
    let default_len = (64 * 1024).min(max_len);
    let Some(h) = header.and_then(|s| s.strip_prefix("bytes=")) else {
        return (0, default_len);
    };
    let Some((s, e)) = h.split_once('-') else {
        return (0, default_len);
    };
    let start: usize = s.trim().parse().unwrap_or(0);
    let len = if e.trim().is_empty() {
        default_len
    } else {
        e.trim()
            .parse::<usize>()
            .map(|end_inclusive| end_inclusive.saturating_add(1).saturating_sub(start))
            .unwrap_or(default_len)
            .min(max_len)
    };
    (start, len)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn serve_connection(
    mut stream: Box<dyn MultiplexerStream>,
    peer: PeerIdentity,
    transport: Arc<dyn MultiplexerTransport>,
    auth: Arc<Mutex<AuthPolicy>>,
    paired_tokens: Arc<PairedTokenStore>,
    pairing: Arc<PairingStore>,
    backend: Arc<dyn MultiplexerBackend>,
    hub: Arc<MultiplexerHub>,
    stop: Arc<AtomicBool>,
) {
    let Ok(head) = read_http_head(stream.as_mut()) else {
        return;
    };
    let path = head.target.split('?').next().unwrap_or(&head.target);

    // 1. Unauthenticated liveness probe.
    if head.method == "GET" && path == "/v1/health" {
        let body = serde_json::json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "protocol_min": PROTOCOL_MIN_VERSION,
        })
        .to_string();
        let _ = write_http_response(
            stream.as_mut(),
            "200 OK",
            "application/json",
            &[],
            body.as_bytes(),
        );
        return;
    }

    // Reject browser-initiated requests (`Origin` / `Sec-Fetch-Site`) to prevent
    // Cross-Site WebSocket Hijacking (CSWSH) and CSRF against ambient tailnet IP auth.
    // Native `MultiplexerClient` never sends browser origin headers.
    if head.headers.contains_key("origin") || head.headers.contains_key("sec-fetch-site") {
        backend.log(format!(
            "rejected browser-origin request on {path} from {}",
            peer.display_label()
        ));
        let _ = write_http_response(
            stream.as_mut(),
            "403 Forbidden",
            "application/json",
            &[],
            br#"{"error":"cross-origin browser requests are not allowed"}"#,
        );
        return;
    }

    // 2. Single-use pairing code exchange (authenticated by the one-time code itself).
    if head.method == "POST" && path == "/v1/pair/exchange" {
        let Ok(body) = read_body(stream.as_mut(), &head, 4096) else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "application/json",
                &[],
                br#"{"error":"invalid body"}"#,
            );
            return;
        };
        let Ok(req) = serde_json::from_slice::<PairExchangeRequest>(&body) else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "application/json",
                &[],
                br#"{"error":"malformed pair exchange request"}"#,
            );
            return;
        };
        match pairing.redeem(&req.code) {
            Ok(active) => {
                // Mint a persistent per-device bearer token so this paired device
                // survives host restarts and can be individually revoked.
                let issued_token = match paired_tokens.issue(&req.client_name, active.level) {
                    Ok((_, raw)) => Some(raw),
                    Err(e) => {
                        backend.log(format!("failed to issue paired device token: {e}"));
                        active.granted_token
                    }
                };
                backend.log(format!(
                    "pairing redeemed by {} ({})",
                    req.client_name,
                    peer.display_label()
                ));
                backend.on_status_changed();
                let resp = PairExchangeResponse {
                    host_name: backend.host_name(),
                    base_url: format!("https://{}", transport.authority()),
                    cert_fingerprint: transport.cert_fingerprint(),
                    token: issued_token,
                    permissions: PeerPermissions::for_level(active.level),
                };
                let json = serde_json::to_vec(&resp).unwrap_or_default();
                let _ =
                    write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
            }
            Err(reason) => {
                backend.log(format!(
                    "pairing rejected from {}: {reason}",
                    peer.display_label()
                ));
                let body = serde_json::json!({ "error": reason }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "403 Forbidden",
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
            }
        }
        return;
    }

    // 3. All remaining endpoints require transport/token authorization.
    let bearer = bearer_from_headers(&head.headers);
    let (perms, paired_token_id) = match auth.lock().unwrap().authorize(&peer, bearer) {
        Ok(p) => (p, None),
        Err(reason) => {
            if let Some(tok) = bearer
                && let Some((tid, p)) = paired_tokens.verify_and_touch(tok)
            {
                (p, Some(tid))
            } else {
                backend.log(format!(
                    "auth rejected {} on {path}: {reason}",
                    peer.display_label()
                ));
                let body = serde_json::json!({ "error": reason }).to_string();
                let status = if reason.starts_with("unauthorized") {
                    "401 Unauthorized"
                } else {
                    "403 Forbidden"
                };
                let _ = write_http_response(
                    stream.as_mut(),
                    status,
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
                return;
            }
        }
    };

    // 4. WebSocket upgrade on `/v1/multiplexer`.
    if head.method == "GET" && path == "/v1/multiplexer" {
        let Some(ws_key) = head.headers.get("sec-websocket-key") else {
            let _ = write_http_response(
                stream.as_mut(),
                "400 Bad Request",
                "text/plain",
                &[],
                b"missing Sec-WebSocket-Key",
            );
            return;
        };
        let accept = ws::derive_accept_key(ws_key.as_bytes());
        let upgrade = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if stream.write_all(upgrade.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
        let ws = WebSocket::from_raw_socket(
            PrefixedStream {
                prefix: head.leftover,
                pos: 0,
                inner: stream,
            },
            Role::Server,
            Some(WsConfig {
                max_message_size: Some(MAX_EDIT_BYTES + (1 << 20)),
                max_frame_size: Some(MAX_EDIT_BYTES + (1 << 20)),
            }),
        );
        serve_websocket(ws, peer, perms, paired_token_id, backend, hub, stop);
        return;
    }

    // 5. Authenticated REST endpoints.
    if head.method == "GET" && path == "/v1/session" {
        let info = SessionInfo {
            protocol: PROTOCOL_VERSION,
            session_id: backend.session_id(),
            host: backend.host_name(),
            macros_version: env!("CARGO_PKG_VERSION").to_string(),
            cwd: backend.cwd(),
            capabilities: backend.capabilities(),
            buffer_count: backend.list_buffers().len(),
            client_count: hub.client_count(),
            peer_user: peer.tailnet_user.clone(),
            peer_node: peer.tailnet_node.clone(),
            permissions: perms,
        };
        let json = serde_json::to_vec(&info).unwrap_or_default();
        let _ = write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
        return;
    }

    if head.method == "GET" && path == "/v1/buffers" {
        let list = backend.list_buffers();
        let json = serde_json::to_vec(&list).unwrap_or_default();
        let _ = write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
        return;
    }

    if head.method == "GET"
        && let Some(rest) = path.strip_prefix("/v1/buffers/")
        && let Some(id_str) = rest.strip_suffix("/bytes")
        && let Ok(buf_id) = id_str.parse::<u64>()
    {
        // Support either query `?offset=N&len=M` or HTTP `Range: bytes=s-e`.
        let mut offset = None;
        let mut len = None;
        if let Some((_, query)) = head.target.split_once('?') {
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "offset" => offset = v.parse::<usize>().ok(),
                        "len" => len = v.parse::<usize>().ok(),
                        _ => {}
                    }
                }
            }
        }
        let (req_off, req_len) = match (offset, len) {
            (Some(o), Some(l)) => (o, l.min(MAX_EDIT_BYTES)),
            (Some(o), None) => (o, (64 * 1024).min(MAX_EDIT_BYTES)),
            _ => parse_byte_range(
                head.headers.get("range").map(String::as_str),
                MAX_EDIT_BYTES,
            ),
        };
        match backend.read_buffer_bytes(buf_id, req_off, req_len) {
            Ok((bytes, total)) => {
                let total_s = total.to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "200 OK",
                    "application/octet-stream",
                    &[("X-Total-Length", &total_s)],
                    &bytes,
                );
            }
            Err((_, msg)) => {
                let body = serde_json::json!({ "error": msg }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "404 Not Found",
                    "application/json",
                    &[],
                    body.as_bytes(),
                );
            }
        }
        return;
    }

    if head.method == "GET"
        && let Some(sha) = path.strip_prefix("/v1/blobs/")
        && sha.len() == 64
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        match backend.read_blob(&sha.to_ascii_lowercase()) {
            Some(bytes) => {
                let _ = write_http_response(
                    stream.as_mut(),
                    "200 OK",
                    "application/octet-stream",
                    &[("Cache-Control", "public, max-age=31536000, immutable")],
                    &bytes,
                );
            }
            None => {
                let _ = write_http_response(
                    stream.as_mut(),
                    "404 Not Found",
                    "application/json",
                    &[],
                    br#"{"error":"blob not found"}"#,
                );
            }
        }
        return;
    }

    if head.method == "POST" && path == "/v1/uploads" {
        if !perms.can_edit {
            let _ = write_http_response(
                stream.as_mut(),
                "403 Forbidden",
                "application/json",
                &[],
                br#"{"error":"read-only access"}"#,
            );
            return;
        }
        if let Some(cl_str) = head.headers.get("content-length") {
            match cl_str.parse::<usize>() {
                Ok(cl) if cl > MAX_UPLOAD_BYTES => {
                    let body = serde_json::json!({
                        "error": format!("upload exceeds {} byte limit", MAX_UPLOAD_BYTES)
                    })
                    .to_string();
                    let _ = write_http_response(
                        stream.as_mut(),
                        "413 Payload Too Large",
                        "application/json",
                        &[],
                        body.as_bytes(),
                    );
                    return;
                }
                Err(_) => {
                    let _ = write_http_response(
                        stream.as_mut(),
                        "400 Bad Request",
                        "application/json",
                        &[],
                        br#"{"error":"malformed Content-Length"}"#,
                    );
                    return;
                }
                Ok(_) => {}
            }
        }
        let body = match read_body_with_timeout(
            stream.as_mut(),
            &head,
            MAX_UPLOAD_BYTES,
            Duration::from_secs(60),
        ) {
            Ok(b) => b,
            Err(e) => {
                let err_body = serde_json::json!({
                    "error": format!("invalid upload body: {e}")
                })
                .to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    "400 Bad Request",
                    "application/json",
                    &[],
                    err_body.as_bytes(),
                );
                return;
            }
        };
        let raw_name = head
            .target
            .split_once('?')
            .and_then(|(_, q)| {
                q.split('&').find_map(|pair| {
                    pair.split_once('=')
                        .filter(|(k, _)| *k == "filename")
                        .map(|(_, v)| percent_decode_utf8(v))
                })
            })
            .or_else(|| head.headers.get("x-filename").cloned())
            .unwrap_or_else(|| "upload".into());
        let buf_id_param: Option<BufferId> = head
            .target
            .split_once('?')
            .and_then(|(_, q)| {
                q.split('&').find_map(|pair| {
                    pair.split_once('=')
                        .filter(|(k, _)| *k == "buf_id")
                        .and_then(|(_, v)| v.parse::<BufferId>().ok())
                })
            })
            .or_else(|| {
                head.headers
                    .get("x-buffer-id")
                    .and_then(|v| v.parse::<BufferId>().ok())
            });

        let result = match buf_id_param {
            Some(buf_id) => backend.upload_buffer_image(buf_id, &raw_name, &body),
            None => backend.stage_upload(&raw_name, &body),
        };
        match result {
            Ok(resp) => {
                backend.log(format!(
                    "staged upload ({} bytes) from {} -> {}",
                    resp.size,
                    peer.display_label(),
                    resp.path
                ));
                let json = serde_json::to_vec(&resp).unwrap_or_default();
                let _ =
                    write_http_response(stream.as_mut(), "200 OK", "application/json", &[], &json);
            }
            Err((code, msg)) => {
                let status = match code {
                    ErrorCode::PayloadTooLarge => "413 Payload Too Large",
                    ErrorCode::Forbidden => "403 Forbidden",
                    ErrorCode::BufferNotFound => "404 Not Found",
                    ErrorCode::InvalidRequest | ErrorCode::ReadOnlyOrNarrowed => "400 Bad Request",
                    _ => "500 Internal Server Error",
                };
                let err_body = serde_json::json!({ "error": msg }).to_string();
                let _ = write_http_response(
                    stream.as_mut(),
                    status,
                    "application/json",
                    &[],
                    err_body.as_bytes(),
                );
            }
        }
        return;
    }

    let _ = write_http_response(
        stream.as_mut(),
        "404 Not Found",
        "application/json",
        &[],
        br#"{"error":"not found"}"#,
    );
}

/// Replays any leftover bytes already read past `\r\n\r\n` into our WebSocket reader.
pub(super) struct PrefixedStream {
    prefix: Vec<u8>,
    pos: usize,
    pub(super) inner: Box<dyn MultiplexerStream>,
}

impl Read for PrefixedStream {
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

impl Write for PrefixedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
