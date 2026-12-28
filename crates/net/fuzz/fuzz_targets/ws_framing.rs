#![no_main]

use std::io::{self, Read, Write};

use libfuzzer_sys::fuzz_target;
use net::ws::{self, Message, Role, WebSocket, WsConfig, WsError};

/// In-memory `Read + Write` stream that optionally injects `WouldBlock` and
/// delivers short reads to exercise WebSocket frame buffering & recovery.
struct MemStream<'a> {
    input: &'a [u8],
    pos: usize,
    output: Vec<u8>,
    inject_would_block: bool,
    tick: usize,
}

impl<'a> MemStream<'a> {
    fn new(input: &'a [u8], inject_would_block: bool) -> Self {
        Self {
            input,
            pos: 0,
            output: Vec::new(),
            inject_would_block,
            tick: 0,
        }
    }
}

impl Read for MemStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.input.len() || buf.is_empty() {
            return Ok(0);
        }
        self.tick += 1;
        if self.inject_would_block && self.tick.is_multiple_of(3) {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "fuzz"));
        }
        let chunk = if self.inject_would_block {
            ((self.tick % 7) + 1).min(buf.len())
        } else {
            buf.len()
        };
        let n = chunk.min(self.input.len() - self.pos);
        buf[..n].copy_from_slice(&self.input[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for MemStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Cap captured writes so repeated pings/closes never bloat memory.
        if self.output.len() < 64 * 1024 {
            let take = buf.len().min(64 * 1024 - self.output.len());
            self.output.extend_from_slice(&buf[..take]);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn drain_ws(mut ws: WebSocket<MemStream<'_>>) {
    let mut steps = 0usize;
    while steps < 64 {
        steps += 1;
        match ws.read() {
            Ok(Message::Ping(_)) => {
                let _ = ws.flush();
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(ref e)) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }

    let cfg = WsConfig {
        max_message_size: Some(64 * 1024),
        max_frame_size: Some(32 * 1024),
    };

    // 1. Raw frame decoding in Server and Client roles, with and without WouldBlock.
    for role in [Role::Server, Role::Client] {
        drain_ws(WebSocket::from_raw_socket(
            MemStream::new(data, false),
            role,
            Some(cfg),
        ));
        drain_ws(WebSocket::from_raw_socket(
            MemStream::new(data, true),
            role,
            Some(cfg),
        ));
    }

    // 2. Server-side and client-side HTTP Upgrade handshake parsing.
    if let Ok(ws) = ws::accept(MemStream::new(data, false)) {
        drain_ws(ws);
    }
    let _ = ws::client_with_config(
        "ws://example.com/ws",
        &[("X-Fuzz", "1")],
        MemStream::new(data, false),
        Some(cfg),
    );

    // 3. Round-trip: client -> server and server -> client frame encoding/decoding.
    let payload = &data[..data.len().min(2048)];
    let msg = if let Ok(s) = std::str::from_utf8(payload) {
        Message::Text(s.to_string())
    } else {
        Message::Binary(payload.to_vec())
    };
    let mut client =
        WebSocket::from_raw_socket(MemStream::new(&[], false), Role::Client, Some(cfg));
    client.send(msg.clone()).expect("client send");
    let wire = client.get_ref().output.clone();
    let mut server =
        WebSocket::from_raw_socket(MemStream::new(&wire, true), Role::Server, Some(cfg));
    loop {
        match server.read() {
            Ok(decoded) => {
                assert_eq!(decoded, msg);
                break;
            }
            Err(WsError::Io(ref e)) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("server roundtrip read failed: {e}"),
        }
    }
});
