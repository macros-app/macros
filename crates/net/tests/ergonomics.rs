//! Public API ergonomics & integration tests for the `net` crate.

use std::io::{self, Cursor, Read, Write};
use std::net::IpAddr;

use net::prelude::*;

/// In-memory duplex stream (reads from `rx`, writes into `tx`) for testing
/// WebSocket framing without needing a real socket.
struct MemPipe {
    rx: Cursor<Vec<u8>>,
    tx: Vec<u8>,
}

impl Read for MemPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.rx.read(buf)
    }
}

impl Write for MemPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn url_parsing_and_agent_defaults_are_ergonomic() {
    let https = parse_url("https://api.example.com/v1/items?limit=10#frag").unwrap();
    assert_eq!(https.scheme, "https");
    assert_eq!(https.host, "api.example.com");
    assert_eq!(https.port, 443);
    assert_eq!(https.host_header, "api.example.com");
    assert_eq!(https.target, "/v1/items?limit=10");
    assert!(https.is_tls());

    let ws = parse_url("ws://[::1]:9000/chat").unwrap();
    assert_eq!(ws.host, "::1");
    assert_eq!(ws.port, 9000);
    assert_eq!(ws.host_header, "[::1]:9000");
    assert!(!ws.is_tls());

    let agent = HttpAgent::default();
    assert_eq!(agent.max_redirects, 10);
    assert!(!agent.http_status_as_error);
}

#[test]
fn websocket_client_to_server_framing_round_trips_in_memory() {
    let mut client = WebSocket::from_raw_socket(
        MemPipe {
            rx: Cursor::new(Vec::new()),
            tx: Vec::new(),
        },
        Role::Client,
        None,
    );
    client
        .send(Message::Text("hello-net-crate".into()))
        .expect("send text");
    client
        .send(Message::Binary(vec![0, 1, 2, 255]))
        .expect("send binary");
    client.flush().unwrap();

    let wire = std::mem::take(&mut client.get_mut().tx);
    let mut server = WebSocket::from_raw_socket(
        MemPipe {
            rx: Cursor::new(wire),
            tx: Vec::new(),
        },
        Role::Server,
        None,
    );

    let m1 = server.read().expect("read text");
    assert_eq!(m1.to_text().unwrap(), "hello-net-crate");
    let m2 = server.read().expect("read binary");
    assert_eq!(m2, Message::Binary(vec![0, 1, 2, 255]));
}

#[test]
fn dns_resolv_conf_and_tls_provider_work() {
    let ns = net::parse_resolv_conf_nameservers(
        "# comment\nnameserver 1.1.1.1\nnameserver 2606:4700:4700::1111\n",
    );
    assert_eq!(
        ns,
        vec![
            "1.1.1.1".parse::<IpAddr>().unwrap(),
            "2606:4700:4700::1111".parse::<IpAddr>().unwrap(),
        ]
    );

    // Ensure the shared ring CryptoProvider initializes cleanly.
    let _provider = crypto_provider();
}
