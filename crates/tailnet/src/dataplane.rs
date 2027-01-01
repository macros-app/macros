//! Pure-Rust Tailscale data plane:
//! - **DERP v2 relay client** (`DerpClient`, NaCl box handshake, frame codec).
//! - **WireGuard peer engine** (`WgPeerTable` handling Type 1/2/4 over DERP/UDP).
//! - **`smoltcp` userspace dual-stack IPv4 + IPv6 TCP listener on `:443`**
//!   bridging accepted TCP sockets into `rustls::ServerConnection` + `WhoIs`
//!   [`PeerIdentity`] -> [`TailnetConn`].

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{
    Socket as TcpSocket, SocketBuffer as TcpSocketBuffer, State as TcpState,
};
use smoltcp::time::Instant as SmolInstant;
#[cfg(any(test, feature = "test-support"))]
use smoltcp::wire::IpEndpoint;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

use crate::control::NetmapState;
use crate::http::{MaybeTlsStream, connect_endpoint, read_exact_retrying, read_http_head_exact};
use crate::noise::{
    Keypair, WG_MSG_INITIATION, WG_MSG_TRANSPORT, WgSession, nacl_box_seal, wg_respond_with_ts,
};
use crate::types::{TailnetConn, TailnetStream};

/// Tailscale DERP v2 protocol constants.
pub const DERP_MAGIC: &[u8; 8] = b"DERP\xF0\x9F\x94\x91";
pub const DERP_FRAME_SERVER_KEY: u8 = 0x01;
pub const DERP_FRAME_CLIENT_INFO: u8 = 0x02;
pub const DERP_FRAME_SERVER_INFO: u8 = 0x03;
pub const DERP_FRAME_SEND_PACKET: u8 = 0x04;
pub const DERP_FRAME_RECV_PACKET: u8 = 0x05;
pub const DERP_FRAME_KEEP_ALIVE: u8 = 0x06;
pub const DERP_FRAME_NOTE_PREFERRED: u8 = 0x07;
pub const DERP_FRAME_PING: u8 = 0x12;
pub const DERP_FRAME_PONG: u8 = 0x13;

/// Maximum buffered receive bytes per `ChannelPipe` before applying TCP window backpressure.
const CHANNEL_PIPE_RX_CAP: usize = 256 * 1024;

/// Userspace MTU safe across both IPv4 and IPv6 WireGuard + DERP paths.
pub const TAILNET_MTU: usize = 1280;

// ── DERP v2 Wire Framing & Client ───────────────────────────────────────────

pub fn derp_write_frame<W: Write>(w: &mut W, frame_type: u8, payload: &[u8]) -> io::Result<()> {
    let len = (payload.len() as u32).to_be_bytes();
    w.write_all(&[frame_type, len[0], len[1], len[2], len[3]])?;
    w.write_all(payload)?;
    w.flush()
}

pub fn derp_read_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    // Wait for the first byte with whatever read timeout the caller configured;
    // if nothing is ready yet, return WouldBlock/TimedOut cleanly with 0 bytes consumed.
    let mut hdr = [0u8; 5];
    match r.read(&mut hdr[..1])? {
        0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "DERP EOF")),
        1 => {}
        _ => unreachable!(),
    }
    // Once a frame has started, read the rest of header + payload retrying transient
    // short poll timeouts so a split TCP segment never desyncs framing.
    read_exact_retrying(r, &mut hdr[1..], Duration::from_secs(5), "DERP")?;
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("DERP frame too large: {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    read_exact_retrying(r, &mut buf, Duration::from_secs(5), "DERP")?;
    Ok((hdr[0], buf))
}

/// Connected Tailscale DERP v2 relay client.
pub struct DerpClient {
    stream: MaybeTlsStream,
}

impl DerpClient {
    /// Connect to a DERP relay URL (`https://derp1.tailscale.com` or `http://127.0.0.1:port`),
    /// perform the HTTP `Upgrade: DERP` and NaCl `crypto_box` handshake.
    pub fn connect(
        derp_url: &str,
        node_key: &Keypair,
        pinned_fingerprint: Option<&str>,
    ) -> Result<Self, String> {
        let (mut stream, ep) =
            connect_endpoint(derp_url, pinned_fingerprint, Duration::from_secs(10))?;
        let host_hdr = ep.host_header();
        let req = format!(
            "GET {}/derp HTTP/1.1\r\n\
             Host: {host_hdr}\r\n\
             Upgrade: DERP\r\n\
             Connection: Upgrade\r\n\r\n",
            ep.base_path
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| format!("DERP upgrade write: {e}"))?;

        let head_str = read_http_head_exact(&mut stream, 8192)?;
        if !head_str.starts_with("HTTP/1.1 101") {
            return Err(format!(
                "DERP upgrade rejected: {}",
                head_str.lines().next().unwrap_or("")
            ));
        }

        // 1. Read SERVER_KEY frame (`DERP🔑` + 32-byte server pubkey).
        let (ftype, sk_payload) =
            derp_read_frame(&mut stream).map_err(|e| format!("DERP read SERVER_KEY: {e}"))?;
        if ftype != DERP_FRAME_SERVER_KEY || sk_payload.len() < 40 || &sk_payload[..8] != DERP_MAGIC
        {
            return Err("DERP invalid SERVER_KEY frame".into());
        }
        let mut server_pub = [0u8; 32];
        server_pub.copy_from_slice(&sk_payload[8..40]);

        // 2. Send CLIENT_INFO (`our_pub || nacl_box({"version":2})`).
        let info_json = br#"{"version":2}"#;
        let boxed = nacl_box_seal(&node_key.secret, &server_pub, info_json)?;
        let mut client_info = Vec::with_capacity(32 + boxed.len());
        client_info.extend_from_slice(&node_key.public);
        client_info.extend_from_slice(&boxed);
        derp_write_frame(&mut stream, DERP_FRAME_CLIENT_INFO, &client_info)
            .map_err(|e| format!("DERP write CLIENT_INFO: {e}"))?;

        // 3. Read SERVER_INFO frame.
        let (ftype, _) =
            derp_read_frame(&mut stream).map_err(|e| format!("DERP read SERVER_INFO: {e}"))?;
        if ftype != DERP_FRAME_SERVER_INFO {
            return Err(format!("DERP expected SERVER_INFO (3), got {ftype}"));
        }

        // 4. Mark as preferred relay.
        let _ = derp_write_frame(&mut stream, DERP_FRAME_NOTE_PREFERRED, &[1]);
        stream.set_read_timeout(Some(Duration::from_millis(5)));
        Ok(Self { stream })
    }

    /// Send an encrypted WireGuard packet to peer `dst_pub` through DERP.
    pub fn send_packet(&mut self, dst_pub: &[u8; 32], wg_packet: &[u8]) -> io::Result<()> {
        let mut payload = Vec::with_capacity(32 + wg_packet.len());
        payload.extend_from_slice(dst_pub);
        payload.extend_from_slice(wg_packet);
        derp_write_frame(&mut self.stream, DERP_FRAME_SEND_PACKET, &payload)
    }

    /// Send a DERP keepalive frame.
    pub fn send_keepalive(&mut self) -> io::Result<()> {
        derp_write_frame(&mut self.stream, DERP_FRAME_KEEP_ALIVE, &[])
    }

    /// Non-blocking / timed poll for one incoming `(src_peer_pub, wg_packet)` frame.
    /// Automatically echoes `DERP_FRAME_PING` (`0x12`) with `DERP_FRAME_PONG` (`0x13`).
    pub fn poll_packet(&mut self) -> io::Result<Option<([u8; 32], Vec<u8>)>> {
        match derp_read_frame(&mut self.stream) {
            Ok((DERP_FRAME_RECV_PACKET, payload)) if payload.len() >= 32 => {
                let mut src = [0u8; 32];
                src.copy_from_slice(&payload[..32]);
                Ok(Some((src, payload[32..].to_vec())))
            }
            Ok((DERP_FRAME_PING, payload)) if payload.len() == 8 => {
                let _ = derp_write_frame(&mut self.stream, DERP_FRAME_PONG, &payload);
                Ok(None)
            }
            Ok((DERP_FRAME_KEEP_ALIVE, _)) => Ok(None),
            Ok(_) => Ok(None),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

// ── WireGuard Peer Table ────────────────────────────────────────────────────

struct PeerSessionSlot {
    current: WgSession,
    /// Newly responded rekey session awaiting the initiator's first Type 4
    /// packet (WireGuard §5.3/§6.2) so outbound TX does not jump ahead of peer.
    next: Option<WgSession>,
    previous: Option<(WgSession, Instant)>,
}

/// Manages active WireGuard handshakes & sessions for all Tailnet peers,
/// supporting seamless 120s rekeying (keeping `next` until confirmed and
/// `previous` for 180s) and anti-replay TAI64N timestamp checks.
pub struct WgPeerTable {
    local_key: Keypair,
    next_index: u32,
    sessions_by_peer: HashMap<[u8; 32], PeerSessionSlot>,
    last_tai64n: HashMap<[u8; 32], [u8; 12]>,
}

/// Result of processing one incoming WireGuard packet: an optional handshake
/// response to transmit back and/or an optional decrypted IP packet.
pub struct WgPacketOutcome {
    pub response: Option<Vec<u8>>,
    pub decrypted_ip: Option<Vec<u8>>,
}

impl WgPeerTable {
    pub fn new(local_key: Keypair) -> Self {
        Self {
            local_key,
            next_index: 100,
            sessions_by_peer: HashMap::new(),
            last_tai64n: HashMap::new(),
        }
    }

    fn alloc_index(&mut self) -> u32 {
        let id = self.next_index;
        self.next_index = self.next_index.wrapping_add(1).max(1);
        id
    }

    fn install_responder_session(&mut self, peer_pub: [u8; 32], session: WgSession) {
        if let Some(slot) = self.sessions_by_peer.get_mut(&peer_pub) {
            // Keep transmitting on `current` until the peer proves it installed
            // `next` by sending a valid Type 4 packet with `next.local_index`.
            slot.next = Some(session);
        } else {
            self.sessions_by_peer.insert(
                peer_pub,
                PeerSessionSlot {
                    current: session,
                    next: None,
                    previous: None,
                },
            );
        }
    }

    /// Process an incoming WireGuard packet from `src_peer`, validating that:
    /// 1. `src_peer` matches the authenticated static public key in Type 1;
    /// 2. `is_known_peer(&peer_pub)` confirms the peer is in our Netmap;
    /// 3. The decrypted TAI64N timestamp is strictly monotonic (anti-replay).
    pub fn on_wg_packet<F>(
        &mut self,
        src_peer: [u8; 32],
        pkt: &[u8],
        is_known_peer: F,
    ) -> Result<WgPacketOutcome, String>
    where
        F: FnOnce(&[u8; 32]) -> bool,
    {
        if pkt.is_empty() {
            return Ok(WgPacketOutcome {
                response: None,
                decrypted_ip: None,
            });
        }
        match pkt[0] {
            WG_MSG_INITIATION => {
                let idx = self.alloc_index();
                let (peer_pub, ts, session, resp) = wg_respond_with_ts(&self.local_key, idx, pkt)?;
                if peer_pub != src_peer {
                    return Err("WireGuard static key does not match DERP sender".into());
                }
                if !is_known_peer(&peer_pub) {
                    return Err("WireGuard initiation from unknown peer not in Netmap".into());
                }
                if let Some(prev_ts) = self.last_tai64n.get(&peer_pub)
                    && ts <= *prev_ts
                {
                    return Err("WireGuard initiation replayed TAI64N timestamp".into());
                }
                self.last_tai64n.insert(peer_pub, ts);
                self.install_responder_session(peer_pub, session);
                Ok(WgPacketOutcome {
                    response: Some(resp),
                    decrypted_ip: None,
                })
            }
            WG_MSG_TRANSPORT => {
                let Some(slot) = self.sessions_by_peer.get_mut(&src_peer) else {
                    return Err("WireGuard transport packet for unknown session".into());
                };
                if pkt.len() < 8 {
                    return Err("WireGuard transport packet truncated".into());
                }
                let recv_idx = u32::from_le_bytes(pkt[4..8].try_into().unwrap());
                if let Some((_, ts)) = &slot.previous
                    && ts.elapsed() > Duration::from_secs(180)
                {
                    slot.previous = None;
                }
                let ip = if recv_idx == slot.current.local_index {
                    slot.current.decapsulate(pkt)?
                } else if slot
                    .next
                    .as_ref()
                    .is_some_and(|n| recv_idx == n.local_index)
                {
                    let mut next = slot.next.take().unwrap();
                    match next.decapsulate(pkt) {
                        Ok(ip) => {
                            let old = std::mem::replace(&mut slot.current, next);
                            slot.previous = Some((old, Instant::now()));
                            ip
                        }
                        Err(e) => {
                            slot.next = Some(next);
                            return Err(e);
                        }
                    }
                } else if let Some((ref mut prev, _)) = slot.previous
                    && recv_idx == prev.local_index
                {
                    prev.decapsulate(pkt)?
                } else {
                    return Err("WireGuard transport receiver index mismatch".into());
                };
                Ok(WgPacketOutcome {
                    response: None,
                    decrypted_ip: Some(ip),
                })
            }
            other => Err(format!("unsupported WireGuard packet type {other}")),
        }
    }

    /// Encrypt an outbound IP packet for `dst_peer` (returns `None` if no session yet).
    pub fn encapsulate(&mut self, dst_peer: &[u8; 32], ip_pkt: &[u8]) -> Option<Vec<u8>> {
        self.sessions_by_peer
            .get_mut(dst_peer)
            .and_then(|s| s.current.encapsulate(ip_pkt).ok())
    }
}

// ── smoltcp Virtual IP Device + ChannelStream (TailnetStream) ───────────────────

/// In-memory IP packet queue implementing `smoltcp::phy::Device` (`Medium::Ip`).
#[derive(Default)]
pub struct VirtualIpDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
}

impl VirtualIpDevice {
    pub fn new() -> Self {
        Self {
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        }
    }

    pub fn push_rx(&mut self, pkt: Vec<u8>) {
        self.rx_queue.push_back(pkt);
    }

    pub fn pop_tx(&mut self) -> Option<Vec<u8>> {
        self.tx_queue.pop_front()
    }
}

pub struct VirtualRxToken(Vec<u8>);

impl RxToken for VirtualRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

pub struct VirtualTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl<'a> TxToken for VirtualTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.0.push_back(buf);
        r
    }
}

impl Device for VirtualIpDevice {
    type RxToken<'a> = VirtualRxToken;
    type TxToken<'a> = VirtualTxToken<'a>;

    fn receive(&mut self, _ts: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((VirtualRxToken(pkt), VirtualTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _ts: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VirtualTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = TAILNET_MTU;
        caps
    }
}

/// Shared bidirectional byte pipe bridging one `smoltcp` TCP socket to a blocking
/// `rustls::ServerConnection` thread on the host.
#[derive(Default)]
struct PipeInner {
    rx: VecDeque<u8>,
    tx: VecDeque<u8>,
    closed_rx: bool,
    closed_tx: bool,
    /// Socket is completely gone/dropped; `tx` will never be drained again.
    net_closed: bool,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    nonblocking: bool,
}

#[derive(Clone, Default)]
pub struct ChannelPipe {
    inner: Arc<(Mutex<PipeInner>, Condvar)>,
}

impl ChannelPipe {
    /// Push bytes received from the `smoltcp` TCP socket into the reader buffer.
    pub fn push_from_net(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.rx.extend(data);
        cv.notify_all();
    }

    /// Drain bytes written by the TLS/HTTP handler to transmit over `smoltcp`.
    pub fn drain_to_net(&self, max: usize) -> Vec<u8> {
        let (lock, _) = &*self.inner;
        let mut g = lock.lock().unwrap();
        let n = g.tx.len().min(max);
        g.tx.drain(..n).collect()
    }

    pub fn with_initial_read_timeout(timeout: Duration) -> Self {
        let pipe = Self::default();
        pipe.inner.0.lock().unwrap().read_timeout = Some(timeout);
        pipe
    }

    pub fn rx_len(&self) -> usize {
        self.inner.0.lock().unwrap().rx.len()
    }

    pub fn tx_is_empty(&self) -> bool {
        self.inner.0.lock().unwrap().tx.is_empty()
    }

    pub fn mark_app_closed(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.closed_tx = true;
        cv.notify_all();
    }

    pub fn mark_net_closed(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.closed_rx = true;
        cv.notify_all();
    }

    /// Mark both directions dead once the underlying TCP socket is removed or dropped
    /// so blocked writers return `BrokenPipe` instead of waiting forever.
    pub fn mark_net_dead(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        g.closed_rx = true;
        g.net_closed = true;
        cv.notify_all();
    }

    pub fn is_app_closed(&self) -> bool {
        self.inner.0.lock().unwrap().closed_tx
    }
}

impl Read for ChannelPipe {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        let deadline = g.read_timeout.map(|d| Instant::now() + d);
        while g.rx.is_empty() && !g.closed_rx {
            if g.nonblocking {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "tailnet pipe would block",
                ));
            }
            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "tailnet read timeout",
                    ));
                }
                let (ng, res) = cv.wait_timeout(g, dl - now).unwrap();
                g = ng;
                if res.timed_out() && g.rx.is_empty() && !g.closed_rx {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "tailnet read timeout",
                    ));
                }
            } else {
                g = cv.wait(g).unwrap();
            }
        }
        if g.rx.is_empty() {
            return Ok(0);
        }
        let n = g.rx.len().min(out.len());
        for slot in &mut out[..n] {
            *slot = g.rx.pop_front().unwrap();
        }
        Ok(n)
    }
}

const CHANNEL_PIPE_TX_CAP: usize = 2 * 1024 * 1024;
const MAX_ACTIVE_TAILNET_CONNS: usize = 128;

impl Write for ChannelPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap();
        let deadline = g.write_timeout.map(|d| Instant::now() + d);
        while g.tx.len() >= CHANNEL_PIPE_TX_CAP && !(g.closed_tx || g.net_closed) {
            if g.nonblocking {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "tailnet tx buffer full",
                ));
            }
            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "tailnet write timeout",
                    ));
                }
                let (ng, res) = cv.wait_timeout(g, dl - now).unwrap();
                g = ng;
                if res.timed_out()
                    && g.tx.len() >= CHANNEL_PIPE_TX_CAP
                    && !(g.closed_tx || g.net_closed)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "tailnet write timeout",
                    ));
                }
            } else {
                g = cv.wait(g).unwrap();
            }
        }
        if g.closed_tx || g.net_closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "tailnet stream closed",
            ));
        }
        let avail = CHANNEL_PIPE_TX_CAP.saturating_sub(g.tx.len());
        let n = buf.len().min(avail);
        g.tx.extend(&buf[..n]);
        cv.notify_all();
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// TLS-wrapped userspace TCP stream implementing [`TailnetStream`].
pub struct TailnetTlsStream {
    inner: StreamOwned<ServerConnection, ChannelPipe>,
}

impl TailnetTlsStream {
    pub fn new(tls_cfg: Arc<ServerConfig>, pipe: ChannelPipe) -> Result<Self, String> {
        let conn = ServerConnection::new(tls_cfg)
            .map_err(|e| format!("tailnet TLS ServerConnection init: {e}"))?;
        Ok(Self {
            inner: StreamOwned::new(conn, pipe),
        })
    }
}

impl Read for TailnetTlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for TailnetTlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Drop for TailnetTlsStream {
    fn drop(&mut self) {
        self.inner.conn.send_close_notify();
        let _ = self.inner.conn.write_tls(&mut self.inner.sock);
        self.inner.sock.mark_app_closed();
    }
}

impl TailnetStream for TailnetTlsStream {
    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        let (lock, cv) = &*self.inner.sock.inner;
        lock.lock().unwrap().read_timeout = dur;
        cv.notify_all();
        Ok(())
    }

    fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        let (lock, cv) = &*self.inner.sock.inner;
        lock.lock().unwrap().write_timeout = dur;
        cv.notify_all();
        Ok(())
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        let (lock, cv) = &*self.inner.sock.inner;
        lock.lock().unwrap().nonblocking = nonblocking;
        cv.notify_all();
        Ok(())
    }
}

// ── Userspace smoltcp :443 Listener Engine ──────────────────────────────────

struct ActiveTcpConn {
    handle: SocketHandle,
    pipe: ChannelPipe,
}

/// Drives a dual-stack IPv4 + IPv6 `smoltcp` TCP listener on `listen_port` (443),
/// accepting inbound connections, wrapping them in `rustls` + `WhoIs`, and
/// forwarding encrypted IP packets through [`WgPeerTable`] over [`DerpClient`].
pub struct TailnetDataPlane {
    device: VirtualIpDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    listen_port: u16,
    listeners: Vec<SocketHandle>,
    active: Vec<ActiveTcpConn>,
    peers: WgPeerTable,
    netmap: Arc<RwLock<NetmapState>>,
    tls_cfg: Arc<ServerConfig>,
    accept_tx: std::sync::mpsc::SyncSender<TailnetConn>,
    start_instant: Instant,
}

impl TailnetDataPlane {
    pub fn new(
        local_key: Keypair,
        local_v4: Ipv4Addr,
        local_v6: Option<Ipv6Addr>,
        listen_port: u16,
        netmap: Arc<RwLock<NetmapState>>,
        tls_cfg: Arc<ServerConfig>,
        accept_tx: std::sync::mpsc::SyncSender<TailnetConn>,
    ) -> Self {
        let mut device = VirtualIpDevice::new();
        let cfg = IfaceConfig::new(HardwareAddress::Ip);
        let start_instant = Instant::now();
        let mut iface = Interface::new(cfg, &mut device, SmolInstant::from_millis(0));
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(local_v4), 10));
            if let Some(v6) = local_v6 {
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(v6), 48));
            }
        });
        let _ = iface.routes_mut().add_default_ipv4_route(local_v4);
        if let Some(v6) = local_v6 {
            let _ = iface.routes_mut().add_default_ipv6_route(v6);
        }

        let mut sockets = SocketSet::new(vec![]);
        let mut listeners = Vec::new();
        for _ in 0..4 {
            listeners.push(spawn_listener_socket(&mut sockets, listen_port));
        }

        Self {
            device,
            iface,
            sockets,
            listen_port,
            listeners,
            active: Vec::new(),
            peers: WgPeerTable::new(local_key),
            netmap,
            tls_cfg,
            accept_tx,
            start_instant,
        }
    }

    fn smol_now(&self) -> SmolInstant {
        SmolInstant::from_millis(self.start_instant.elapsed().as_millis() as i64)
    }

    /// Feed one inbound WireGuard packet from `src_peer`, enforcing Netmap peer
    /// membership and WireGuard cryptokey routing (`AllowedIPs` source IP check),
    /// returning any immediate handshake response packet.
    pub fn ingest_wg_packet(&mut self, src_peer: [u8; 32], wg_pkt: &[u8]) -> Option<Vec<u8>> {
        let nm = self.netmap.clone();
        match self.peers.on_wg_packet(src_peer, wg_pkt, |pub_key| {
            nm.read().unwrap().peer_by_key.contains_key(pub_key)
        }) {
            Ok(outcome) => {
                if let Some(ip_pkt) = outcome.decrypted_ip
                    && !ip_pkt.is_empty()
                    && let Some(src_ip) = extract_src_ip(&ip_pkt)
                    && self.netmap.read().unwrap().peer_owns_ip(&src_peer, src_ip)
                {
                    self.device.push_rx(ip_pkt);
                }
                outcome.response
            }
            Err(_) => None,
        }
    }

    /// Poll `smoltcp`, accept new TCP `:443` connections, bridge bytes to/from
    /// active `ChannelPipe`s, and return outbound `(dst_peer_pub, wg_packet)`s.
    pub fn poll(&mut self) -> Vec<([u8; 32], Vec<u8>)> {
        let now = self.smol_now();
        self.iface.poll(now, &mut self.device, &mut self.sockets);

        // 1. Check listener sockets for newly established (or closed/aborted) TCP connections.
        let mut newly_accepted = Vec::new();
        for slot in &mut self.listeners {
            let handle = *slot;
            let sock = self.sockets.get_mut::<TcpSocket>(handle);
            if sock.state() == TcpState::Closed && sock.remote_endpoint().is_none() {
                // Replenish listener slot aborted by SYN+RST before handshake completed.
                self.sockets.remove(handle);
                *slot = spawn_listener_socket(&mut self.sockets, self.listen_port);
                continue;
            }
            if sock.state() != TcpState::Listen && sock.remote_endpoint().is_some() {
                let remote_ep = sock.remote_endpoint().unwrap();
                let remote_ip = smol_to_std_ip(remote_ep.addr);
                let accepted_ok =
                    if self.active.len() + newly_accepted.len() < MAX_ACTIVE_TAILNET_CONNS {
                        let pipe = ChannelPipe::with_initial_read_timeout(Duration::from_secs(10));
                        let peer_identity = self
                            .netmap
                            .read()
                            .unwrap()
                            .whois_by_ip(remote_ip, remote_ep.port);
                        TailnetTlsStream::new(self.tls_cfg.clone(), pipe.clone())
                            .ok()
                            .and_then(|tls_stream| {
                                self.accept_tx
                                    .try_send(TailnetConn {
                                        stream: Box::new(tls_stream),
                                        peer: peer_identity,
                                    })
                                    .ok()
                                    .map(|()| pipe)
                            })
                    } else {
                        None
                    };
                if let Some(pipe) = accepted_ok {
                    newly_accepted.push(ActiveTcpConn { handle, pipe });
                } else {
                    sock.abort();
                    self.sockets.remove(handle);
                }
                // Replace listener slot with a fresh listening socket.
                *slot = spawn_listener_socket(&mut self.sockets, self.listen_port);
            }
        }
        self.active.extend(newly_accepted);

        // 2. Pump bytes between active smoltcp sockets and their ChannelPipes.
        let mut to_remove = Vec::new();
        for (idx, conn) in self.active.iter().enumerate() {
            let sock = self.sockets.get_mut::<TcpSocket>(conn.handle);
            if sock.can_recv() && conn.pipe.rx_len() < CHANNEL_PIPE_RX_CAP {
                let _ = sock.recv(|data| {
                    conn.pipe.push_from_net(data);
                    (data.len(), ())
                });
            }
            if matches!(
                sock.state(),
                TcpState::CloseWait
                    | TcpState::Closing
                    | TcpState::LastAck
                    | TcpState::TimeWait
                    | TcpState::Closed
            ) && !sock.can_recv()
            {
                // Peer closed its send half: wake blocked readers with EOF immediately.
                conn.pipe.mark_net_closed();
            }
            if sock.can_send() {
                let avail = sock.send_capacity().saturating_sub(sock.send_queue());
                if avail > 0 {
                    let out = conn.pipe.drain_to_net(avail);
                    if !out.is_empty() {
                        let sent = sock.send_slice(&out).unwrap_or(0);
                        if sent < out.len() {
                            // Push unsent tail back to the front of tx queue.
                            let (lock, _) = &*conn.pipe.inner;
                            let mut g = lock.lock().unwrap();
                            for &b in out[sent..].iter().rev() {
                                g.tx.push_front(b);
                            }
                        } else {
                            conn.pipe.inner.1.notify_all();
                        }
                    }
                }
            }
            if conn.pipe.is_app_closed() && conn.pipe.tx_is_empty() && sock.is_open() {
                sock.close();
            }
            if !sock.is_active() || sock.state() == TcpState::Closed {
                conn.pipe.mark_net_dead();
                to_remove.push(idx);
            }
        }
        for idx in to_remove.into_iter().rev() {
            let removed = self.active.swap_remove(idx);
            self.sockets.remove(removed.handle);
        }

        // 3. Re-poll smoltcp to flush newly written TCP segments into `device.tx_queue`.
        let now2 = self.smol_now();
        self.iface.poll(now2, &mut self.device, &mut self.sockets);

        // 4. Encapsulate every outbound IP packet into WireGuard for its destination peer.
        let mut outbound = Vec::new();
        while let Some(ip_pkt) = self.device.pop_tx() {
            if let Some(dst_ip) = extract_dst_ip(&ip_pkt) {
                let peer_key_opt = {
                    let nm = self.netmap.read().unwrap();
                    nm.peer_by_ip
                        .get(&dst_ip)
                        .and_then(|id| nm.peers.get(id))
                        .map(|p| p.key)
                };
                if let Some(peer_key) = peer_key_opt
                    && let Some(wg_pkt) = self.peers.encapsulate(&peer_key, &ip_pkt)
                {
                    outbound.push((peer_key, wg_pkt));
                }
            }
        }
        outbound
    }

    /// Run the data-plane event loop over a connected [`DerpClient`] until `stop` is set.
    pub fn run_with_derp(&mut self, mut derp: DerpClient, stop: Arc<AtomicBool>) {
        let mut last_keepalive = Instant::now();
        while !stop.load(Ordering::SeqCst) {
            // Drain inbound DERP packets.
            for _ in 0..32 {
                match derp.poll_packet() {
                    Ok(Some((src_pub, wg_pkt))) => {
                        if let Some(resp) = self.ingest_wg_packet(src_pub, &wg_pkt) {
                            let _ = derp.send_packet(&src_pub, &resp);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => return,
                }
            }

            // Pump smoltcp + send outbound WireGuard packets via DERP.
            for (dst_pub, wg_pkt) in self.poll() {
                if derp.send_packet(&dst_pub, &wg_pkt).is_err() {
                    return;
                }
            }

            if last_keepalive.elapsed() >= Duration::from_secs(30) {
                if derp.send_keepalive().is_err() {
                    return;
                }
                last_keepalive = Instant::now();
            }
        }
    }
}

impl Drop for TailnetDataPlane {
    fn drop(&mut self) {
        for conn in &self.active {
            conn.pipe.mark_net_dead();
        }
    }
}

fn spawn_listener_socket(sockets: &mut SocketSet<'static>, port: u16) -> SocketHandle {
    let rx = TcpSocketBuffer::new(vec![0u8; 64 * 1024]);
    let tx = TcpSocketBuffer::new(vec![0u8; 64 * 1024]);
    let mut sock = TcpSocket::new(rx, tx);
    let _ = sock.listen(port);
    sockets.add(sock)
}

fn smol_to_std_ip(addr: IpAddress) -> IpAddr {
    match addr {
        IpAddress::Ipv4(v4) => IpAddr::V4(v4),
        IpAddress::Ipv6(v6) => IpAddr::V6(v6),
    }
}

pub fn extract_src_ip(ip_pkt: &[u8]) -> Option<IpAddr> {
    if ip_pkt.is_empty() {
        return None;
    }
    match ip_pkt[0] >> 4 {
        4 if ip_pkt.len() >= 20 => Some(IpAddr::V4(Ipv4Addr::new(
            ip_pkt[12], ip_pkt[13], ip_pkt[14], ip_pkt[15],
        ))),
        6 if ip_pkt.len() >= 40 => {
            let mut b = [0u8; 16];
            b.copy_from_slice(&ip_pkt[8..24]);
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

pub fn extract_dst_ip(ip_pkt: &[u8]) -> Option<IpAddr> {
    if ip_pkt.is_empty() {
        return None;
    }
    match ip_pkt[0] >> 4 {
        4 if ip_pkt.len() >= 20 => Some(IpAddr::V4(Ipv4Addr::new(
            ip_pkt[16], ip_pkt[17], ip_pkt[18], ip_pkt[19],
        ))),
        6 if ip_pkt.len() >= 40 => {
            let mut b = [0u8; 16];
            b.copy_from_slice(&ip_pkt[24..40]);
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

/// Helper for tests: construct a `smoltcp` client-side IP stack that
/// opens a TCP connection to `dst_ip:dst_port` over a `WgSession` + `DerpClient`!
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub struct TailnetTestClientStack {
    pub device: VirtualIpDevice,
    pub iface: Interface,
    pub sockets: SocketSet<'static>,
    pub tcp_handle: SocketHandle,
    start: Instant,
}

#[cfg(any(test, feature = "test-support"))]
impl TailnetTestClientStack {
    pub fn new(local_v4: Ipv4Addr, dst_v4: Ipv4Addr, dst_port: u16) -> Self {
        let mut device = VirtualIpDevice::new();
        let cfg = IfaceConfig::new(HardwareAddress::Ip);
        let mut iface = Interface::new(cfg, &mut device, SmolInstant::from_millis(0));
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(local_v4), 10));
        });
        let _ = iface.routes_mut().add_default_ipv4_route(local_v4);

        let mut sockets = SocketSet::new(vec![]);
        let rx = TcpSocketBuffer::new(vec![0u8; 64 * 1024]);
        let tx = TcpSocketBuffer::new(vec![0u8; 64 * 1024]);
        let mut sock = TcpSocket::new(rx, tx);
        let cx = iface.context();
        let _ = sock.connect(
            cx,
            IpEndpoint::new(IpAddress::Ipv4(dst_v4), dst_port),
            49152,
        );
        let tcp_handle = sockets.add(sock);
        Self {
            device,
            iface,
            sockets,
            tcp_handle,
            start: Instant::now(),
        }
    }

    pub fn poll(&mut self) {
        let now = SmolInstant::from_millis(self.start.elapsed().as_millis() as i64);
        self.iface.poll(now, &mut self.device, &mut self.sockets);
    }
}
