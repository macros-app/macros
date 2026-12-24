//! Pure-Rust RFC 6455 WebSocket client & server framing and handshake (replaces `tungstenite`).
//!
//! Operates over any caller-provided `Read + Write` stream (plain TCP or Macros's
//! own `rustls` TLS stream), so no second TLS stack is pulled in.

use std::fmt;
use std::io::{self, Read, Write};

use base64::Engine as _;

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Whether this WebSocket endpoint acts as client (masks outbound frames) or
/// server (expects masked inbound frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Client,
    Server,
}

/// Limits enforced on inbound WebSocket frames and reassembled messages.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WsConfig {
    pub(crate) max_message_size: Option<usize>,
    pub(crate) max_frame_size: Option<usize>,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_message_size: Some(64 << 20),
            max_frame_size: Some(16 << 20),
        }
    }
}

/// A decoded RFC 6455 WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<Vec<u8>>),
}

impl Message {
    #[cfg(test)]
    pub(crate) fn to_text(&self) -> Result<&str, WsError> {
        match self {
            Message::Text(s) => Ok(s.as_str()),
            Message::Binary(b) => {
                std::str::from_utf8(b).map_err(|e| WsError::Protocol(format!("invalid UTF-8: {e}")))
            }
            _ => Err(WsError::Protocol("not a text message".into())),
        }
    }
}

/// WebSocket transport or protocol error.
#[derive(Debug)]
pub(crate) enum WsError {
    Io(io::Error),
    Protocol(String),
    Http(String),
    Closed,
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WsError::Io(e) => write!(f, "I/O error: {e}"),
            WsError::Protocol(m) => write!(f, "WebSocket protocol error: {m}"),
            WsError::Http(m) => write!(f, "WebSocket handshake error: {m}"),
            WsError::Closed => write!(f, "WebSocket closed"),
        }
    }
}

impl std::error::Error for WsError {}

impl From<io::Error> for WsError {
    fn from(e: io::Error) -> Self {
        WsError::Io(e)
    }
}

/// Generate a random 16-byte base64 `Sec-WebSocket-Key`.
pub(crate) fn generate_key() -> String {
    let mut raw = [0u8; 16];
    let _ = getrandom::fill(&mut raw);
    base64::engine::general_purpose::STANDARD.encode(raw)
}

/// Derive the RFC 6455 `Sec-WebSocket-Accept` value from a client's `Sec-WebSocket-Key`.
pub(crate) fn derive_accept_key(key: &[u8]) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key);
    input.extend_from_slice(WS_GUID);
    let digest = sha1_rfc6455(&input);
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// Perform a client-side RFC 6455 HTTP/1.1 Upgrade handshake over `stream`.
pub(crate) fn client_with_config<S: Read + Write>(
    url: &str,
    extra_headers: &[(&str, &str)],
    mut stream: S,
    config: Option<WsConfig>,
) -> Result<WebSocket<S>, WsError> {
    let parsed = super::http::parse_url(url).map_err(WsError::Http)?;
    let key = generate_key();
    let expected_accept = derive_accept_key(key.as_bytes());

    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
        parsed.target, parsed.host_header
    );
    for &(k, v) in extra_headers {
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("upgrade")
            || k.eq_ignore_ascii_case("connection")
            || k.eq_ignore_ascii_case("sec-websocket-key")
            || k.eq_ignore_ascii_case("sec-websocket-version")
        {
            continue;
        }
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let (head, leftover) = read_http_head(&mut stream)?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| WsError::Http("empty handshake response".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| WsError::Http(format!("malformed status line: {status_line}")))?;
    if status != 101 {
        return Err(WsError::Http(format!(
            "HTTP {status} during WebSocket upgrade ({status_line})"
        )));
    }

    let mut accept = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
        {
            accept = Some(v.trim().to_string());
        }
    }
    if accept.as_deref() != Some(expected_accept.as_str()) {
        return Err(WsError::Http("invalid Sec-WebSocket-Accept header".into()));
    }

    let mut ws = WebSocket::from_raw_socket(stream, Role::Client, config);
    ws.read_buf = leftover;
    Ok(ws)
}

/// Perform a server-side RFC 6455 HTTP/1.1 Upgrade handshake over `stream`.
#[cfg(test)]
pub(crate) fn accept<S: Read + Write>(mut stream: S) -> Result<WebSocket<S>, WsError> {
    let (head, leftover) = read_http_head(&mut stream)?;
    let mut ws_key = None;
    for line in head.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("sec-websocket-key")
        {
            ws_key = Some(v.trim().to_string());
        }
    }
    let key = ws_key.ok_or_else(|| WsError::Http("missing Sec-WebSocket-Key".into()))?;
    let accept = derive_accept_key(key.as_bytes());
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()?;

    let mut ws = WebSocket::from_raw_socket(stream, Role::Server, None);
    ws.read_buf = leftover;
    Ok(ws)
}

/// Buffered RFC 6455 WebSocket stream resilient to non-blocking / short-timeout
/// `WouldBlock` and `TimedOut` reads mid-frame.
pub(crate) struct WebSocket<S> {
    stream: S,
    role: Role,
    config: WsConfig,
    read_buf: Vec<u8>,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
    pending_pong: Option<Vec<u8>>,
}

impl<S: Read + Write> WebSocket<S> {
    pub(crate) fn from_raw_socket(stream: S, role: Role, config: Option<WsConfig>) -> Self {
        Self {
            stream,
            role,
            config: config.unwrap_or_default(),
            read_buf: Vec::new(),
            frag_opcode: None,
            frag_buf: Vec::new(),
            pending_pong: None,
        }
    }

    pub(crate) fn get_ref(&self) -> &S {
        &self.stream
    }

    pub(crate) fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Read the next complete WebSocket message.
    ///
    /// On `WouldBlock`/`TimedOut` the internal read buffer preserves all bytes
    /// already received so the caller can retry on the next poll tick without
    /// losing framing state.
    pub(crate) fn read(&mut self) -> Result<Message, WsError> {
        loop {
            let (fin, opcode, payload) = self.read_frame()?;
            match opcode {
                // Control frames (may interleave fragmented data frames).
                0x8 => {
                    let close_payload = (!payload.is_empty()).then_some(payload);
                    let _ = self.write_frame(0x8, &[]);
                    return Ok(Message::Close(close_payload));
                }
                0x9 => {
                    // Queue Pong so callers calling `ws.flush()` send it without double-ponging.
                    self.pending_pong = Some(payload.clone());
                    return Ok(Message::Ping(payload));
                }
                0xA => return Ok(Message::Pong(payload)),
                // Data frames: Text (1), Binary (2), Continuation (0).
                0x1 | 0x2 => {
                    if self.frag_opcode.is_some() {
                        return Err(WsError::Protocol(
                            "new data frame while fragmented message in progress".into(),
                        ));
                    }
                    if fin {
                        return decode_data_message(opcode, payload);
                    }
                    self.check_message_size(payload.len())?;
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                0x0 => {
                    let Some(orig_op) = self.frag_opcode else {
                        return Err(WsError::Protocol("unexpected continuation frame".into()));
                    };
                    self.check_message_size(self.frag_buf.len().saturating_add(payload.len()))?;
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let full = std::mem::take(&mut self.frag_buf);
                        return decode_data_message(orig_op, full);
                    }
                }
                other => {
                    return Err(WsError::Protocol(format!("unknown opcode 0x{other:x}")));
                }
            }
        }
    }

    /// Send one WebSocket message and flush the underlying stream.
    pub(crate) fn send(&mut self, msg: Message) -> Result<(), WsError> {
        self.flush_pending_pong()?;
        match msg {
            Message::Text(s) => self.write_frame(0x1, s.as_bytes()),
            Message::Binary(b) => self.write_frame(0x2, &b),
            Message::Ping(p) => self.write_frame(0x9, &p),
            Message::Pong(p) => {
                // If caller manually replies to a Ping, drop the auto-queued duplicate.
                self.pending_pong = None;
                self.write_frame(0xA, &p)
            }
            Message::Close(p) => self.write_frame(0x8, p.as_deref().unwrap_or(&[])),
        }
    }

    pub(crate) fn close(&mut self) -> Result<(), WsError> {
        self.write_frame(0x8, &[])
    }

    pub(crate) fn flush(&mut self) -> Result<(), WsError> {
        self.flush_pending_pong()?;
        self.stream.flush()?;
        Ok(())
    }

    fn flush_pending_pong(&mut self) -> Result<(), WsError> {
        if let Some(p) = self.pending_pong.take() {
            self.write_frame(0xA, &p)?;
        }
        Ok(())
    }

    fn check_message_size(&self, len: usize) -> Result<(), WsError> {
        if let Some(max) = self.config.max_message_size
            && len > max
        {
            return Err(WsError::Protocol(format!(
                "message length {len} exceeds max {max}"
            )));
        }
        Ok(())
    }

    fn ensure_bytes(&mut self, needed: usize) -> Result<(), WsError> {
        let mut tmp = [0u8; 8192];
        while self.read_buf.len() < needed {
            let want = (needed - self.read_buf.len()).min(tmp.len());
            match self.stream.read(&mut tmp[..want]) {
                Ok(0) => return Err(WsError::Closed),
                Ok(n) => self.read_buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(WsError::Io(e)),
            }
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), WsError> {
        self.ensure_bytes(2)?;
        let b0 = self.read_buf[0];
        let b1 = self.read_buf[1];
        let fin = (b0 & 0x80) != 0;
        let opcode = b0 & 0x0F;
        let masked = (b1 & 0x80) != 0;
        let len_code = b1 & 0x7F;

        if self.role == Role::Server && !masked {
            return Err(WsError::Protocol("unmasked frame from client".into()));
        }

        let mut header_len = 2usize;
        let payload_len: usize = match len_code {
            0..=125 => len_code as usize,
            126 => {
                header_len += 2;
                self.ensure_bytes(header_len)?;
                u16::from_be_bytes([self.read_buf[2], self.read_buf[3]]) as usize
            }
            127 => {
                header_len += 8;
                self.ensure_bytes(header_len)?;
                let n = u64::from_be_bytes([
                    self.read_buf[2],
                    self.read_buf[3],
                    self.read_buf[4],
                    self.read_buf[5],
                    self.read_buf[6],
                    self.read_buf[7],
                    self.read_buf[8],
                    self.read_buf[9],
                ]);
                usize::try_from(n)
                    .map_err(|_| WsError::Protocol("frame payload length overflow".into()))?
            }
            _ => unreachable!(),
        };

        if let Some(max) = self.config.max_frame_size
            && payload_len > max
        {
            return Err(WsError::Protocol(format!(
                "frame length {payload_len} exceeds max {max}"
            )));
        }
        if opcode >= 0x8 && payload_len > 125 {
            return Err(WsError::Protocol("control frame exceeds 125 bytes".into()));
        }

        let mask_offset = header_len;
        if masked {
            header_len += 4;
        }
        let total = header_len
            .checked_add(payload_len)
            .ok_or_else(|| WsError::Protocol("frame size overflow".into()))?;
        self.ensure_bytes(total)?;

        let mask_key = if masked {
            Some([
                self.read_buf[mask_offset],
                self.read_buf[mask_offset + 1],
                self.read_buf[mask_offset + 2],
                self.read_buf[mask_offset + 3],
            ])
        } else {
            None
        };

        let mut payload = self.read_buf[header_len..total].to_vec();
        self.read_buf.drain(..total);

        if let Some(mask) = mask_key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        Ok((fin, opcode, payload))
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let mask_bit = if self.role == Role::Client { 0x80 } else { 0 };
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0F));
        let len = payload.len();
        if len <= 125 {
            header.push(mask_bit | (len as u8));
        } else if len <= u16::MAX as usize {
            header.push(mask_bit | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(mask_bit | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }

        if self.role == Role::Client {
            let mut mask = [0u8; 4];
            let _ = getrandom::fill(&mut mask);
            header.extend_from_slice(&mask);
            self.stream.write_all(&header)?;
            let mut masked = vec![0u8; payload.len()];
            for (i, (&src, dst)) in payload.iter().zip(masked.iter_mut()).enumerate() {
                *dst = src ^ mask[i & 3];
            }
            self.stream.write_all(&masked)?;
        } else {
            self.stream.write_all(&header)?;
            self.stream.write_all(payload)?;
        }
        self.stream.flush()?;
        Ok(())
    }
}

fn decode_data_message(opcode: u8, payload: Vec<u8>) -> Result<Message, WsError> {
    if opcode == 0x1 {
        let text = String::from_utf8(payload)
            .map_err(|e| WsError::Protocol(format!("invalid UTF-8 text frame: {e}")))?;
        Ok(Message::Text(text))
    } else {
        Ok(Message::Binary(payload))
    }
}

fn read_http_head<S: Read>(stream: &mut S) -> Result<(String, Vec<u8>), WsError> {
    const MAX_HEAD: usize = 64 * 1024;
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let leftover = buf[pos + 4..].to_vec();
            return Ok((head, leftover));
        }
        if buf.len() >= MAX_HEAD {
            return Err(WsError::Http("handshake header exceeded 64 KiB".into()));
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(WsError::Http("EOF during WebSocket handshake".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

/// FIPS 180-4 SHA-1 used exclusively for RFC 6455 `Sec-WebSocket-Accept` key
/// derivation (not used for any security/cryptographic purpose).
fn sha1_rfc6455(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];

    let bit_len = (data.len() as u64) * 8;
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let (blocks, _) = msg.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 80];
        let (words, _) = block.as_chunks::<4>();
        for (dst, &src) in w.iter_mut().take(16).zip(words.iter()) {
            *dst = u32::from_be_bytes(src);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_key_test_vector() {
        // Official RFC 6455 §1.3 test vector.
        assert_eq!(
            derive_accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn client_server_text_binary_and_ping_roundtrip() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut ws = accept(stream).unwrap();
            let msg1 = ws.read().unwrap();
            assert_eq!(msg1, Message::Text("hello".into()));
            ws.send(Message::Binary(vec![1, 2, 3, 4])).unwrap();
            ws.send(Message::Ping(b"ping!".to_vec())).unwrap();
            let pong = ws.read().unwrap();
            assert_eq!(pong, Message::Pong(b"ping!".to_vec()));
            ws.close().unwrap();
        });

        let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut ws =
            client_with_config(&format!("ws://127.0.0.1:{port}/chat"), &[], tcp, None).unwrap();
        ws.send(Message::Text("hello".into())).unwrap();
        assert_eq!(ws.read().unwrap(), Message::Binary(vec![1, 2, 3, 4]));
        assert_eq!(ws.read().unwrap(), Message::Ping(b"ping!".to_vec()));
        ws.flush().unwrap(); // flushes auto-queued Pong
        assert!(matches!(ws.read().unwrap(), Message::Close(_)));
        server.join().unwrap();
    }
}
