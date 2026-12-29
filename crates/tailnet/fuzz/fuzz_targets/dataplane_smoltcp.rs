#![no_main]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, RwLock, mpsc};

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use tailnet::acme::HotCertResolver;
use tailnet::control::{NetmapState, ParsedNode};
use tailnet::dataplane::{TailnetDataPlane, extract_dst_ip, extract_src_ip};
use tailnet::noise::{Keypair, wg_finish_initiator, wg_initiate};
use tailnet::tls::server_tls_config;

const LOCAL_V4: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);
const PEER_V4: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
const SPOOF_V4: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 99);
const LOCAL_V6: Ipv6Addr = Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 1);
const PEER_V6: Ipv6Addr = Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 2);
const LISTEN_PORT: u16 = 443;

#[derive(Arbitrary, Debug)]
enum DataPlaneOp {
    /// Raw WireGuard frame from either the registered peer or an unknown peer.
    RawWg {
        known_peer: bool,
        pkt: Vec<u8>,
    },
    /// Arbitrary IP payload encapsulated inside the authenticated WireGuard session.
    DecryptedRawIp(Vec<u8>),
    /// Synthesized IPv4/TCP packet with valid IPv4 & TCP checksums to reach deep
    /// into `smoltcp`'s TCP state machine, listener replenishment, and TLS accept path.
    Ipv4Tcp {
        spoof_src: bool,
        src_port: u16,
        dst_port_override: Option<u16>,
        seq: u32,
        ack: u32,
        flags: u8,
        window: u16,
        payload: Vec<u8>,
    },
    Poll,
    DrainAccepted,
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
    }
    if let Some(&rem) = chunks.remainder().first() {
        sum += u32::from(rem) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn build_ipv4_tcp_packet(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Vec<u8> {
    let tcp_len = 20 + payload.len();
    let total_len = 20 + tcp_len;
    let mut pkt = vec![0u8; total_len];

    // IPv4 header (20 bytes)
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[8] = 64; // TTL
    pkt[9] = 6; // TCP
    pkt[12..16].copy_from_slice(&src.octets());
    pkt[16..20].copy_from_slice(&dst.octets());
    let ip_cksum = internet_checksum(&pkt[..20]);
    pkt[10..12].copy_from_slice(&ip_cksum.to_be_bytes());

    // TCP header (20 bytes) + payload
    let tcp = &mut pkt[20..];
    tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
    tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    tcp[4..8].copy_from_slice(&seq.to_be_bytes());
    tcp[8..12].copy_from_slice(&ack.to_be_bytes());
    tcp[12] = 5 << 4; // data offset = 20 bytes
    tcp[13] = flags;
    tcp[14..16].copy_from_slice(&window.to_be_bytes());
    tcp[20..].copy_from_slice(payload);

    // TCP checksum over IPv4 pseudo-header + TCP segment
    let mut pseudo = Vec::with_capacity(12 + tcp_len);
    pseudo.extend_from_slice(&src.octets());
    pseudo.extend_from_slice(&dst.octets());
    pseudo.push(0);
    pseudo.push(6);
    pseudo.extend_from_slice(&(tcp_len as u16).to_be_bytes());
    pseudo.extend_from_slice(&pkt[20..]);
    let tcp_cksum = internet_checksum(&pseudo);
    pkt[36..38].copy_from_slice(&tcp_cksum.to_be_bytes());

    pkt
}

fuzz_target!(|ops: Vec<DataPlaneOp>| {
    if ops.is_empty() {
        return;
    }

    let srv_key = Keypair::from_secret([0x22; 32]);
    let cli_key = Keypair::from_secret([0x11; 32]);
    let unknown_key = [0x99; 32];

    let mut nm = NetmapState::default();
    let peer_node = ParsedNode {
        id: 1,
        user_id: 10,
        name: "fuzz-peer".into(),
        key: cli_key.public,
        addresses: vec![IpAddr::V4(PEER_V4), IpAddr::V6(PEER_V6)],
        endpoints: Vec::new(),
        tags: Vec::new(),
        is_tagged: false,
    };
    nm.peer_by_key.insert(cli_key.public, 1);
    nm.peer_by_ip.insert(IpAddr::V4(PEER_V4), 1);
    nm.peer_by_ip.insert(IpAddr::V6(PEER_V6), 1);
    nm.peers.insert(1, peer_node);

    let netmap = Arc::new(RwLock::new(nm));
    let tls_cfg =
        server_tls_config(Arc::new(HotCertResolver::default())).expect("server_tls_config");
    let (accept_tx, accept_rx) = mpsc::sync_channel(16);

    let mut dp = TailnetDataPlane::new(
        srv_key.clone(),
        LOCAL_V4,
        Some(LOCAL_V6),
        LISTEN_PORT,
        netmap,
        tls_cfg,
        accept_tx,
    );

    // Establish one live WireGuard session so decrypted IP packets reach `smoltcp`.
    let (wg_init, init_pkt) = wg_initiate(cli_key.clone(), srv_key.public, 1).expect("wg_initiate");
    let resp_pkt = dp
        .ingest_wg_packet(cli_key.public, &init_pkt)
        .expect("registered peer handshake must succeed");
    let mut cli_sess = wg_finish_initiator(wg_init, &resp_pkt).expect("wg_finish_initiator");

    let mut accepted = Vec::new();

    for op in ops.into_iter().take(48) {
        match op {
            DataPlaneOp::RawWg { known_peer, pkt } => {
                let slice = &pkt[..pkt.len().min(2048)];
                let _ = extract_src_ip(slice);
                let _ = extract_dst_ip(slice);
                let peer = if known_peer {
                    cli_key.public
                } else {
                    unknown_key
                };
                let _ = dp.ingest_wg_packet(peer, slice);
            }
            DataPlaneOp::DecryptedRawIp(raw) => {
                let slice = &raw[..raw.len().min(1280)];
                let _ = extract_src_ip(slice);
                let _ = extract_dst_ip(slice);
                if let Ok(wg_pkt) = cli_sess.encapsulate(slice) {
                    let _ = dp.ingest_wg_packet(cli_key.public, &wg_pkt);
                }
            }
            DataPlaneOp::Ipv4Tcp {
                spoof_src,
                src_port,
                dst_port_override,
                seq,
                ack,
                flags,
                window,
                payload,
            } => {
                let src = if spoof_src { SPOOF_V4 } else { PEER_V4 };
                let dst_port = dst_port_override.unwrap_or(LISTEN_PORT);
                let data = &payload[..payload.len().min(512)];
                let ip_pkt = build_ipv4_tcp_packet(
                    src,
                    LOCAL_V4,
                    src_port.max(1),
                    dst_port,
                    seq,
                    ack,
                    flags,
                    window,
                    data,
                );
                assert_eq!(extract_src_ip(&ip_pkt), Some(IpAddr::V4(src)));
                assert_eq!(extract_dst_ip(&ip_pkt), Some(IpAddr::V4(LOCAL_V4)));
                if let Ok(wg_pkt) = cli_sess.encapsulate(&ip_pkt) {
                    let _ = dp.ingest_wg_packet(cli_key.public, &wg_pkt);
                }
            }
            DataPlaneOp::Poll => {
                let outbound = dp.poll();
                for (dst_peer, _pkt) in outbound {
                    assert_eq!(
                        dst_peer, cli_key.public,
                        "outbound packet addressed to unknown peer"
                    );
                }
                while let Ok(conn) = accept_rx.try_recv() {
                    // Cryptokey routing invariant: spoofed IPs must never be accepted.
                    assert_ne!(
                        conn.peer.remote_addr.ip(),
                        IpAddr::V4(SPOOF_V4),
                        "spoofed peer IP bypassed AllowedIPs filter"
                    );
                    accepted.push(conn);
                }
            }
            DataPlaneOp::DrainAccepted => {
                accepted.clear();
            }
        }
    }

    // Final poll after dropping accepted connections exercises cleanup & listener replenishment.
    accepted.clear();
    let _ = dp.poll();
});
