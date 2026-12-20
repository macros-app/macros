//! Pure-Rust userspace Tailscale device transport (`TailnetTransport`).
//!
//! Registers a dedicated standalone Tailscale device node (`macros-<host>.<tailnet>.ts.net`),
//! handles browser-login device approval (`crate::update::open_url`), provisions
//! automatic Let's Encrypt `*.ts.net` HTTPS certificates via ACME DNS-01
//! (`/machine/set-dns`), runs WireGuard + DERP relay + `smoltcp` `:443` in
//! userspace, resolves connecting peers via `NetmapState::whois_by_ip`, and
//! feeds [`MuxConn`] streams directly into [`crate::mux::server::MuxServer`].

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use rustls::ServerConfig;

use super::{MuxConn, MuxTransport, TransportStatus};

pub mod acme;
pub mod control;
pub mod dataplane;
pub mod noise;

use acme::{HotCertResolver, issue_cert_dns01, load_cached_cert, save_cached_cert};
use control::{
    NetmapState, TailnetProfile, connect_ts2021_noise, fetch_and_apply_map_stream,
    fetch_control_public_key, publish_acme_txt, register_device,
};
use dataplane::{DerpClient, TailnetDataPlane};

/// Callback invoked whenever `TailnetTransport`'s status changes (e.g. `NeedsAuth`,
/// `ProvisioningCert`, `Online`, `Error`) so `*mux*` refreshes live.
pub type StatusCallback = Arc<dyn Fn(TransportStatus) + Send + Sync>;

/// Callback invoked once `SelfNode` is learned from `/machine/map`, supplying
/// `(owner_user_id, owner_login, host_is_tagged)` so the host's `AuthPolicy`
/// locks down to the device creator (fail-closed on `tagged-devices`).
pub type OwnerCallback = Arc<dyn Fn(Option<u64>, Option<String>, bool) + Send + Sync>;

/// Configuration for launching a [`TailnetTransport`].
#[derive(Clone)]
pub struct TailnetConfig {
    pub hostname: String,
    pub control_url: String,
    pub auth_key: Option<String>,
    pub ephemeral: bool,
    pub state_dir: PathBuf,
    pub acme_directory: Option<String>,
    pub derp_url_override: Option<String>,
    pub pinned_control_fingerprint: Option<String>,
    pub open_browser_on_auth: bool,
    pub on_status: Option<StatusCallback>,
    pub on_owner: Option<OwnerCallback>,
}

impl Default for TailnetConfig {
    fn default() -> Self {
        Self {
            hostname: "macros".into(),
            control_url: "https://controlplane.tailscale.com".into(),
            auth_key: None,
            ephemeral: false,
            state_dir: crate::mux::mux_state_dir(),
            acme_directory: None,
            derp_url_override: None,
            pinned_control_fingerprint: None,
            open_browser_on_auth: true,
            on_status: None,
            on_owner: None,
        }
    }
}

/// Pure-Rust Tailscale device transport implementing [`MuxTransport`].
pub struct TailnetTransport {
    status: Arc<RwLock<TransportStatus>>,
    authority: Arc<RwLock<String>>,
    accept_rx: Mutex<Receiver<MuxConn>>,
    stop: Arc<AtomicBool>,
    netmap: Arc<RwLock<NetmapState>>,
    cert_resolver: Arc<HotCertResolver>,
}

impl TailnetTransport {
    /// Start the pure-Rust Tailscale device lifecycle in a background thread.
    /// Returns immediately with initial status; monitor [`Self::status`] or
    /// `cfg.on_status` for `NeedsAuth` -> `ProvisioningCert` -> `Online`.
    pub fn start(cfg: TailnetConfig) -> Self {
        let status = Arc::new(RwLock::new(TransportStatus::Disconnected));
        let authority = Arc::new(RwLock::new(format!("{}.ts.net", cfg.hostname)));
        let (accept_tx, accept_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let netmap = Arc::new(RwLock::new(NetmapState::default()));
        let cert_resolver = Arc::new(HotCertResolver::default());

        let st_bg = status.clone();
        let auth_bg = authority.clone();
        let stop_bg = stop.clone();
        let nm_bg = netmap.clone();
        let cr_bg = cert_resolver.clone();

        let _ = thread::Builder::new()
            .name(format!("mux-tailnet-{}", cfg.hostname))
            .spawn(move || {
                run_tailnet_lifecycle(cfg, st_bg, auth_bg, nm_bg, cr_bg, accept_tx, stop_bg);
            });

        Self {
            status,
            authority,
            accept_rx: Mutex::new(accept_rx),
            stop,
            netmap,
            cert_resolver,
        }
    }

    pub fn netmap(&self) -> Arc<RwLock<NetmapState>> {
        self.netmap.clone()
    }

    pub fn cert_resolver(&self) -> Arc<HotCertResolver> {
        self.cert_resolver.clone()
    }
}

impl MuxTransport for TailnetTransport {
    fn status(&self) -> TransportStatus {
        self.status.read().unwrap().clone()
    }

    fn accept(&self) -> io::Result<MuxConn> {
        let rx = self.accept_rx.lock().unwrap();
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "tailnet transport stopped",
                ));
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(conn) => return Ok(conn),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "tailnet data plane closed",
                    ));
                }
            }
        }
    }

    fn authority(&self) -> String {
        self.authority.read().unwrap().clone()
    }

    fn cert_fingerprint(&self) -> Option<String> {
        // Tailnet uses real Let's Encrypt `*.ts.net` certs trusted by WebPKI.
        None
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn set_status(
    slot: &Arc<RwLock<TransportStatus>>,
    cb: &Option<StatusCallback>,
    next: TransportStatus,
) {
    *slot.write().unwrap() = next.clone();
    if let Some(f) = cb {
        f(next);
    }
}

fn run_tailnet_lifecycle(
    cfg: TailnetConfig,
    status: Arc<RwLock<TransportStatus>>,
    authority: Arc<RwLock<String>>,
    netmap: Arc<RwLock<NetmapState>>,
    cert_resolver: Arc<HotCertResolver>,
    accept_tx: Sender<MuxConn>,
    stop: Arc<AtomicBool>,
) {
    // 1. Open/create persistent profile with advisory filelock.
    let profile = match TailnetProfile::open(&cfg.state_dir, &cfg.hostname, cfg.ephemeral) {
        Ok(p) => p,
        Err(e) => {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::Error { message: e },
            );
            return;
        }
    };

    // 2. Fetch Tailscale control server Noise public key (`GET /key?v=106`).
    let server_pub =
        match fetch_control_public_key(&cfg.control_url, cfg.pinned_control_fingerprint.as_deref())
        {
            Ok(k) => k,
            Err(e) => {
                set_status(
                    &status,
                    &cfg.on_status,
                    TransportStatus::Error {
                        message: format!("control /key failed: {e}"),
                    },
                );
                return;
            }
        };

    // 3. Upgrade to TS2021 Noise_IK encrypted channel.
    let (mut noise_stream, control_host) = match connect_ts2021_noise(
        &cfg.control_url,
        profile.machine_key.clone(),
        server_pub,
        cfg.pinned_control_fingerprint.as_deref(),
    ) {
        Ok(s) => s,
        Err(e) => {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::Error {
                    message: format!("TS2021 Noise handshake failed: {e}"),
                },
            );
            return;
        }
    };

    // 4. Register device (browser login by default, or optional authkey).
    let reg_res = register_device(
        &mut noise_stream,
        &control_host,
        &profile,
        cfg.auth_key.as_deref(),
        |auth_url| {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::NeedsAuth {
                    auth_url: auth_url.to_string(),
                },
            );
            if cfg.open_browser_on_auth {
                let _ = crate::update::open_url(auth_url);
            }
        },
    );
    if let Err(e) = reg_res {
        set_status(
            &status,
            &cfg.on_status,
            TransportStatus::Error {
                message: format!("Tailscale device registration failed: {e}"),
            },
        );
        return;
    }

    // 5. Fetch initial Netmap snapshot (`/machine/map`) so we learn our Tailnet IPs,
    //    `SelfNode` owner identity, `DERPMap`, and `CertDomains`.
    if let Err(e) =
        fetch_and_apply_map_stream(&mut noise_stream, &control_host, &profile, &netmap, Some(1))
    {
        set_status(
            &status,
            &cfg.on_status,
            TransportStatus::Error {
                message: format!("Tailscale netmap fetch failed: {e}"),
            },
        );
        return;
    }

    // Notify host of resolved owner identity (enforces OwnerOnly + tagged-devices guard).
    let (owner_uid, owner_login, is_tagged) = netmap.read().unwrap().self_owner();
    if let Some(on_owner) = &cfg.on_owner {
        on_owner(owner_uid, owner_login, is_tagged);
    }

    // 6. Check `CertDomains` and provision/load Let's Encrypt HTTPS cert via ACME DNS-01.
    let domain = match netmap.read().unwrap().primary_cert_domain() {
        Some(d) => d,
        None => {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::NeedsHttpsEnabled {
                    admin_dns_url: "https://login.tailscale.com/admin/dns".into(),
                    message: "Enable MagicDNS and HTTPS Certificates in Tailscale Admin Console"
                        .into(),
                },
            );
            return;
        }
    };

    *authority.write().unwrap() = domain.clone();
    set_status(
        &status,
        &cfg.on_status,
        TransportStatus::ProvisioningCert {
            fqdn: domain.clone(),
        },
    );

    let certs_dir = profile.certs_dir();
    let cert_pair = if !cfg.ephemeral
        && let Some(cached) = load_cached_cert(&certs_dir, &domain)
    {
        Ok(cached)
    } else {
        // Open a dedicated TS2021 Noise channel for `/machine/set-dns` during ACME DNS-01.
        let acme_res = issue_cert_dns01(cfg.acme_directory.as_deref(), &domain, |dom, txt| {
            let (mut dns_stream, dns_host) = connect_ts2021_noise(
                &cfg.control_url,
                profile.machine_key.clone(),
                server_pub,
                cfg.pinned_control_fingerprint.as_deref(),
            )?;
            publish_acme_txt(&mut dns_stream, &dns_host, &profile, dom, txt)
        });
        if let Ok((ref crt, ref key)) = acme_res
            && !cfg.ephemeral
        {
            let _ = save_cached_cert(&certs_dir, &domain, crt, key);
        }
        acme_res
    };

    let (cert_pem, key_pem) = match cert_pair {
        Ok(pair) => pair,
        Err(e) => {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::Error {
                    message: format!("HTTPS certificate provisioning failed for {domain}: {e}"),
                },
            );
            return;
        }
    };

    if let Err(e) = cert_resolver.update_from_pem(&cert_pem, &key_pem) {
        set_status(
            &status,
            &cfg.on_status,
            TransportStatus::Error {
                message: format!("load TLS certificate failed: {e}"),
            },
        );
        return;
    }

    let tls_cfg = match ServerConfig::builder_with_provider(crate::net::crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS versions: {e}"))
        .map(|b| {
            b.with_no_client_auth()
                .with_cert_resolver(cert_resolver.clone())
        }) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::Error { message: e },
            );
            return;
        }
    };

    // 7. Determine our Tailnet IPv4 + optional IPv6 and pick DERP relay.
    let (local_v4, local_v6, derp_url, derp_region) = {
        let nm = netmap.read().unwrap();
        let addrs = nm
            .self_node
            .as_ref()
            .map(|n| n.addresses.clone())
            .unwrap_or_default();
        let v4 = addrs
            .iter()
            .find_map(|a| match a {
                IpAddr::V4(ip) => Some(*ip),
                _ => None,
            })
            .unwrap_or(Ipv4Addr::new(100, 64, 0, 1));
        let v6 = addrs.iter().find_map(|a| match a {
            IpAddr::V6(ip) => Some(*ip),
            _ => None,
        });
        let (url, region_code) = if let Some(ov) = &cfg.derp_url_override {
            (ov.clone(), Some("custom".to_string()))
        } else {
            nm.derp_regions
                .values()
                .find_map(|r| {
                    let node = r.nodes.first()?;
                    let port = if node.derp_port == 0 {
                        443
                    } else {
                        node.derp_port
                    };
                    let host = if !node.host_name.is_empty() {
                        &node.host_name
                    } else {
                        &node.ipv4
                    };
                    Some((
                        format!("https://{host}:{port}"),
                        Some(r.region_code.clone()),
                    ))
                })
                .unwrap_or_else(|| ("https://derp1.tailscale.com:443".into(), Some("nyc".into())))
        };
        (v4, v6, url, region_code)
    };

    // 8. Spawn background incremental map-stream watcher so peer additions/removals
    //    keep `NetmapState` fresh while the data plane runs.
    let nm_watch = netmap.clone();
    let stop_watch = stop.clone();
    let host_watch = control_host.clone();
    let prof_watch = profile.clone_unlocked();
    let _ = thread::Builder::new()
        .name("mux-tailnet-mapwatch".into())
        .spawn(move || {
            while !stop_watch.load(Ordering::SeqCst) {
                if fetch_and_apply_map_stream(
                    &mut noise_stream,
                    &host_watch,
                    &prof_watch,
                    &nm_watch,
                    Some(1),
                )
                .is_err()
                {
                    break;
                }
            }
        });

    // 9. Connect DERP relay + run `smoltcp` `:443` data plane with automatic reconnect!
    let mut dp = TailnetDataPlane::new(
        profile.node_key.clone(),
        local_v4,
        local_v6,
        443,
        netmap,
        tls_cfg,
        accept_tx,
    );

    let mut announced_online = false;
    while !stop.load(Ordering::SeqCst) {
        match DerpClient::connect(&derp_url, &profile.node_key, None) {
            Ok(derp) => {
                if !announced_online {
                    announced_online = true;
                    set_status(
                        &status,
                        &cfg.on_status,
                        TransportStatus::Online {
                            fqdn: domain.clone(),
                            base_url: format!("https://{domain}"),
                            bind_addr: local_v4.to_string(),
                            cert_fingerprint: None,
                            cert_valid_days: Some(90),
                            derp_region: derp_region.clone(),
                        },
                    );
                }
                dp.run_with_derp(derp, stop.clone());
            }
            Err(e) => {
                if !announced_online {
                    set_status(
                        &status,
                        &cfg.on_status,
                        TransportStatus::Error {
                            message: format!("DERP connect failed: {e}"),
                        },
                    );
                    return;
                }
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
    set_status(&status, &cfg.on_status, TransportStatus::Disconnected);
}

// ── Offline Deterministic End-to-End CI Test Suite ──────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    use rustls::ClientConnection;
    use rustls::pki_types::ServerName;
    use smoltcp::socket::tcp::Socket as TcpSocket;

    use super::control::{
        ControlKeyResponse, DerpMap, DerpNode, DerpRegion, DnsConfig, MapResponse, RegisterRequest,
        RegisterResponse, SetDnsRequest, UserProfile, WireNode,
    };
    use super::dataplane::{
        DERP_FRAME_CLIENT_INFO, DERP_FRAME_KEEP_ALIVE, DERP_FRAME_RECV_PACKET,
        DERP_FRAME_SEND_PACKET, DERP_FRAME_SERVER_INFO, DERP_FRAME_SERVER_KEY, DERP_MAGIC,
        TailnetTestClientStack, derp_read_frame, derp_write_frame,
    };
    use super::noise::{
        Keypair, Ts2021NoiseStream, nacl_box_open, wg_finish_initiator, wg_initiate,
    };
    use crate::mux::BufferId;
    use crate::mux::PeerPermissions;
    use crate::mux::protocol::{BufferSummary, ClientMsg, ErrorCode, ServerMsg};
    use crate::mux::server::{MuxBackend, MuxHub, MuxServer};
    use crate::mux::transport::AuthPolicy;
    use crate::mux::transport::local_https::client_tls_config;

    type DerpPeerTx = Sender<([u8; 32], Vec<u8>)>;
    type DerpPeersMap = Arc<Mutex<HashMap<[u8; 32], DerpPeerTx>>>;
    type DnsRecordsLog = Arc<Mutex<Vec<(String, String)>>>;

    /// Spawn an in-process mock DERP v2 relay that authenticates peers via NaCl
    /// `crypto_box` and forwards `SEND_PACKET` frames as `RECV_PACKET` frames!
    fn spawn_mock_derp() -> (String, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let server_key = Arc::new(Keypair::generate().unwrap());
        let peers: DerpPeersMap = Arc::new(Mutex::new(HashMap::new()));

        thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let _ = sock.set_read_timeout(Some(Duration::from_millis(10)));
                        let sk = server_key.clone();
                        let peers_c = peers.clone();
                        let stop_c = stop_bg.clone();
                        thread::spawn(move || {
                            // Read HTTP GET /derp upgrade request.
                            let mut head = Vec::new();
                            let mut b = [0u8; 1];
                            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
                            while !head.ends_with(b"\r\n\r\n") && head.len() < 4096 {
                                if sock.read_exact(&mut b).is_err() {
                                    return;
                                }
                                head.push(b[0]);
                            }
                            let _ = sock.write_all(
                                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: DERP\r\nConnection: Upgrade\r\n\r\n",
                            );
                            // 1. Send SERVER_KEY.
                            let mut sk_pl = Vec::with_capacity(40);
                            sk_pl.extend_from_slice(DERP_MAGIC);
                            sk_pl.extend_from_slice(&sk.public);
                            let _ = derp_write_frame(&mut sock, DERP_FRAME_SERVER_KEY, &sk_pl);
                            // 2. Read & verify CLIENT_INFO via nacl_box_open.
                            let Ok((DERP_FRAME_CLIENT_INFO, ci)) = derp_read_frame(&mut sock)
                            else {
                                return;
                            };
                            if ci.len() < 32 {
                                return;
                            }
                            let mut peer_pub = [0u8; 32];
                            peer_pub.copy_from_slice(&ci[..32]);
                            if nacl_box_open(&sk.secret, &peer_pub, &ci[32..]).is_err() {
                                return;
                            }
                            // Register peer BEFORE sending SERVER_INFO so any packet sent
                            // immediately after `DerpClient::connect()` returns is routed!
                            let (tx, rx) = mpsc::channel::<([u8; 32], Vec<u8>)>();
                            peers_c.lock().unwrap().insert(peer_pub, tx);
                            // 3. Send SERVER_INFO.
                            let _ = derp_write_frame(&mut sock, DERP_FRAME_SERVER_INFO, b"{}");
                            let _ = sock.set_read_timeout(Some(Duration::from_millis(5)));

                            while !stop_c.load(Ordering::SeqCst) {
                                // Flush outbound RECV_PACKET frames destined for this peer.
                                while let Ok((src, pkt)) = rx.try_recv() {
                                    let mut pl = Vec::with_capacity(32 + pkt.len());
                                    pl.extend_from_slice(&src);
                                    pl.extend_from_slice(&pkt);
                                    if derp_write_frame(&mut sock, DERP_FRAME_RECV_PACKET, &pl)
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                                match derp_read_frame(&mut sock) {
                                    Ok((DERP_FRAME_SEND_PACKET, pl)) if pl.len() >= 32 => {
                                        let mut dst = [0u8; 32];
                                        dst.copy_from_slice(&pl[..32]);
                                        if let Some(dst_tx) = peers_c.lock().unwrap().get(&dst) {
                                            let _ = dst_tx.send((peer_pub, pl[32..].to_vec()));
                                        }
                                    }
                                    Ok((DERP_FRAME_KEEP_ALIVE, _)) => {}
                                    Ok(_) => {}
                                    Err(e)
                                        if e.kind() == io::ErrorKind::WouldBlock
                                            || e.kind() == io::ErrorKind::TimedOut => {}
                                    Err(_) => break,
                                }
                            }
                            peers_c.lock().unwrap().remove(&peer_pub);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), stop)
    }

    /// Extract the raw uncompressed EC P-256 public key bytes (65 B) from a PKCS#10 CSR.
    struct MockCsrPubKey(Vec<u8>);
    impl rcgen::PublicKeyData for MockCsrPubKey {
        fn der_bytes(&self) -> &[u8] {
            &self.0
        }
        fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
            &rcgen::PKCS_ECDSA_P256_SHA256
        }
    }

    fn extract_pubkey_from_csr(csr: &[u8]) -> MockCsrPubKey {
        fn next_tlv(buf: &[u8]) -> (&[u8], &[u8], &[u8]) {
            let mut idx = 1usize;
            let len = if buf[idx] & 0x80 == 0 {
                let l = buf[idx] as usize;
                idx += 1;
                l
            } else {
                let nbytes = (buf[idx] & 0x7f) as usize;
                idx += 1;
                let mut l = 0usize;
                for &b in &buf[idx..idx + nbytes] {
                    l = (l << 8) | b as usize;
                }
                idx += nbytes;
                l
            };
            let full = &buf[..idx + len];
            let body = &buf[idx..idx + len];
            let rest = &buf[idx + len..];
            (full, body, rest)
        }
        let (_, outer, _) = next_tlv(csr);
        let (_, cri, _) = next_tlv(outer);
        let (_, _, after_ver) = next_tlv(cri);
        let (_, _, after_subj) = next_tlv(after_ver);
        let (_, spki_body, _) = next_tlv(after_subj);
        let (_, _, after_alg) = next_tlv(spki_body);
        let (_, bit_string, _) = next_tlv(after_alg);
        // First byte of ASN.1 BIT STRING is unused-bits count (0x00).
        MockCsrPubKey(bit_string[1..].to_vec())
    }

    /// Spawn an in-process mock RFC 8555 ACME server that parses the client's
    /// CSR, extracts its SubjectPublicKeyInfo, signs a real X.509 cert with a
    /// mock CA, and records the issued leaf cert SHA-256 fingerprint!
    fn spawn_mock_acme(domain: &str) -> (String, Arc<Mutex<Option<String>>>, Arc<AtomicBool>) {
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
        use sha2::{Digest, Sha256};

        let ca_kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut ca_params = rcgen::CertificateParams::new(vec!["Mock ACME CA".into()]).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_issuer = rcgen::Issuer::new(ca_params, ca_kp);

        let issued_pem: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let issued_fp: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let base_bg = base.clone();
        let pem_bg = issued_pem.clone();
        let fp_bg = issued_fp.clone();
        let dom_bg = domain.to_string();

        thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut reader = BufReader::new(sock.try_clone().unwrap());
                        let mut req_line = String::new();
                        if reader.read_line(&mut req_line).is_err() {
                            continue;
                        }
                        let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                        let mut cl = 0usize;
                        loop {
                            let mut h = String::new();
                            if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                                break;
                            }
                            if let Some((k, v)) = h.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut body_bytes = vec![0u8; cl];
                        if cl > 0 {
                            let _ = reader.read_exact(&mut body_bytes);
                        }
                        let (status, ct, loc, body): (&str, &str, Option<String>, String) =
                            match path {
                                "/directory" => (
                                    "200 OK",
                                    "application/json",
                                    None,
                                    serde_json::json!({
                                        "newNonce": format!("{base_bg}/new-nonce"),
                                        "newAccount": format!("{base_bg}/new-account"),
                                        "newOrder": format!("{base_bg}/new-order"),
                                    })
                                    .to_string(),
                                ),
                                "/new-nonce" => {
                                    ("204 No Content", "text/plain", None, String::new())
                                }
                                "/new-account" => (
                                    "201 Created",
                                    "application/json",
                                    Some(format!("{base_bg}/acct/1")),
                                    r#"{"status":"valid"}"#.into(),
                                ),
                                "/new-order" => (
                                    "201 Created",
                                    "application/json",
                                    Some(format!("{base_bg}/order/1")),
                                    serde_json::json!({
                                        "status": "pending",
                                        "authorizations": [format!("{base_bg}/authz/1")],
                                        "finalize": format!("{base_bg}/finalize/1"),
                                    })
                                    .to_string(),
                                ),
                                "/authz/1" => (
                                    "200 OK",
                                    "application/json",
                                    None,
                                    serde_json::json!({
                                        "status": "pending",
                                        "challenges": [{
                                            "type": "dns-01",
                                            "url": format!("{base_bg}/chal/1"),
                                            "token": "mock-dns01-token-xyz",
                                        }]
                                    })
                                    .to_string(),
                                ),
                                "/chal/1" => (
                                    "200 OK",
                                    "application/json",
                                    None,
                                    r#"{"status":"valid"}"#.into(),
                                ),
                                "/order/1" => (
                                    "200 OK",
                                    "application/json",
                                    None,
                                    serde_json::json!({
                                        "status": "ready",
                                        "authorizations": [format!("{base_bg}/authz/1")],
                                        "finalize": format!("{base_bg}/finalize/1"),
                                    })
                                    .to_string(),
                                ),
                                "/finalize/1" => {
                                    // Parse JWS payload -> CSR DER -> extract SPKI -> sign with mock CA!
                                    let jws: serde_json::Value =
                                        serde_json::from_slice(&body_bytes).unwrap();
                                    let pl_b64 = jws["payload"].as_str().unwrap();
                                    let pl_json: serde_json::Value =
                                        serde_json::from_slice(&B64URL.decode(pl_b64).unwrap())
                                            .unwrap();
                                    let csr_der =
                                        B64URL.decode(pl_json["csr"].as_str().unwrap()).unwrap();
                                    let pub_key = extract_pubkey_from_csr(&csr_der);
                                    let leaf_params =
                                        rcgen::CertificateParams::new(vec![dom_bg.clone()])
                                            .unwrap();
                                    let leaf = leaf_params.signed_by(&pub_key, &ca_issuer).unwrap();
                                    let fp = hex::encode(Sha256::digest(leaf.der().as_ref()));
                                    *fp_bg.lock().unwrap() = Some(fp);
                                    *pem_bg.lock().unwrap() = Some(leaf.pem());
                                    (
                                        "200 OK",
                                        "application/json",
                                        None,
                                        serde_json::json!({
                                            "status": "valid",
                                            "authorizations": [],
                                            "finalize": format!("{base_bg}/finalize/1"),
                                            "certificate": format!("{base_bg}/cert/1"),
                                        })
                                        .to_string(),
                                    )
                                }
                                "/cert/1" => (
                                    "200 OK",
                                    "application/pem-certificate-chain",
                                    None,
                                    pem_bg.lock().unwrap().clone().unwrap_or_default(),
                                ),
                                _ => ("404 Not Found", "text/plain", None, "not found".into()),
                            };
                        let mut resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nReplay-Nonce: n1234\r\nContent-Length: {}\r\n",
                            body.len()
                        );
                        if let Some(l) = loc {
                            resp.push_str(&format!("Location: {l}\r\n"));
                        }
                        resp.push_str("\r\n");
                        let _ = sock.write_all(resp.as_bytes());
                        let _ = sock.write_all(body.as_bytes());
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("{base}/directory"), issued_fp, stop)
    }

    /// Spawn an in-process mock TS2021 control server verifying Noise_IK,
    /// browser-login AuthURL flow, `/machine/map`, and `/machine/set-dns`!
    fn spawn_mock_control(
        domain: String,
        owner_peer_pub: [u8; 32],
        foreign_peer_pub: [u8; 32],
        tagged_peer_pub: [u8; 32],
    ) -> (String, DnsRecordsLog, Arc<AtomicBool>) {
        let server_key = Arc::new(Keypair::generate().unwrap());
        let dns_records: DnsRecordsLog = Arc::new(Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let dns_bg = dns_records.clone();

        thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
                        let sk = server_key.clone();
                        let dns_c = dns_bg.clone();
                        let dom = domain.clone();
                        thread::spawn(move || {
                            let mut head = Vec::new();
                            let mut b = [0u8; 1];
                            while !head.ends_with(b"\r\n\r\n") && head.len() < 4096 {
                                if sock.read_exact(&mut b).is_err() {
                                    return;
                                }
                                head.push(b[0]);
                            }
                            let head_str = String::from_utf8_lossy(&head);
                            let first = head_str.lines().next().unwrap_or("");
                            if first.starts_with("GET /key") {
                                let body = serde_json::to_vec(&ControlKeyResponse {
                                    public_key: format!("mkey:{}", hex::encode(sk.public)),
                                    legacy_public_key: String::new(),
                                })
                                .unwrap();
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                                    body.len()
                                );
                                let _ = sock.write_all(hdr.as_bytes());
                                let _ = sock.write_all(&body);
                                return;
                            }
                            if first.starts_with("POST /ts2021") {
                                let _ = sock.write_all(
                                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: tailscale-control-protocol\r\nConnection: Upgrade\r\n\r\n",
                                );
                                let Ok(mut ns) = Ts2021NoiseStream::accept(sock, &sk) else {
                                    return;
                                };
                                // Handle inner HTTP requests over the Noise stream.
                                loop {
                                    let mut ih = Vec::new();
                                    let mut ib = [0u8; 1];
                                    while !ih.ends_with(b"\r\n\r\n") && ih.len() < 8192 {
                                        if ns.read_exact(&mut ib).is_err() {
                                            return;
                                        }
                                        ih.push(ib[0]);
                                    }
                                    let ih_str = String::from_utf8_lossy(&ih);
                                    let path = ih_str
                                        .lines()
                                        .next()
                                        .and_then(|l| l.split_whitespace().nth(1))
                                        .unwrap_or("");
                                    let cl = ih_str
                                        .lines()
                                        .skip(1)
                                        .find_map(|l| {
                                            let (k, v) = l.split_once(':')?;
                                            k.trim()
                                                .eq_ignore_ascii_case("content-length")
                                                .then(|| v.trim().parse::<usize>().ok())
                                                .flatten()
                                        })
                                        .unwrap_or(0);
                                    let mut body = vec![0u8; cl];
                                    if cl > 0 && ns.read_exact(&mut body).is_err() {
                                        return;
                                    }
                                    match path {
                                        "/machine/register" => {
                                            let req: RegisterRequest =
                                                serde_json::from_slice(&body).unwrap();
                                            let resp = if req.followup.is_none() {
                                                // Step 1: return browser login approval URL!
                                                RegisterResponse {
                                                    auth_url:
                                                        "https://login.tailscale.com/a/mock-approve"
                                                            .into(),
                                                    machine_authorized: false,
                                                    ..Default::default()
                                                }
                                            } else {
                                                // Step 2: browser approved!
                                                RegisterResponse {
                                                    machine_authorized: true,
                                                    ..Default::default()
                                                }
                                            };
                                            let rb = serde_json::to_vec(&resp).unwrap();
                                            let h = format!(
                                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                                                rb.len()
                                            );
                                            let _ = ns.write_all(h.as_bytes());
                                            let _ = ns.write_all(&rb);
                                            let _ = ns.flush();
                                        }
                                        "/machine/set-dns" => {
                                            let req: SetDnsRequest =
                                                serde_json::from_slice(&body).unwrap();
                                            dns_c.lock().unwrap().push((req.name, req.value));
                                            let rb = br#"{"status":"ok"}"#;
                                            let h = format!(
                                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                                                rb.len()
                                            );
                                            let _ = ns.write_all(h.as_bytes());
                                            let _ = ns.write_all(rb);
                                            let _ = ns.flush();
                                        }
                                        "/machine/map" => {
                                            let map_req: serde_json::Value =
                                                serde_json::from_slice(&body).unwrap();
                                            let self_key = map_req["NodeKey"]
                                                .as_str()
                                                .unwrap_or("")
                                                .to_string();
                                            let mut regions = HashMap::new();
                                            regions.insert(
                                                "900".into(),
                                                DerpRegion {
                                                    region_id: 900,
                                                    region_code: "mock".into(),
                                                    region_name: "Mock DERP".into(),
                                                    nodes: vec![DerpNode {
                                                        name: "mock1".into(),
                                                        region_id: 900,
                                                        host_name: "127.0.0.1".into(),
                                                        ipv4: "127.0.0.1".into(),
                                                        derp_port: 443,
                                                    }],
                                                },
                                            );
                                            let mr = MapResponse {
                                                domain: "tail.ts.net".into(),
                                                dns_config: Some(DnsConfig {
                                                    cert_domains: vec![dom.clone()],
                                                }),
                                                derp_map: Some(DerpMap { regions }),
                                                user_profiles: vec![
                                                    UserProfile {
                                                        id: 1001,
                                                        login_name: "kyle@example.com".into(),
                                                        display_name: "Kyle".into(),
                                                    },
                                                    UserProfile {
                                                        id: 2002,
                                                        login_name: "stranger@example.com".into(),
                                                        display_name: "Stranger".into(),
                                                    },
                                                    UserProfile {
                                                        id: 3003,
                                                        login_name: "tagged-devices".into(),
                                                        display_name: "Tagged".into(),
                                                    },
                                                ],
                                                node: Some(WireNode {
                                                    id: 1,
                                                    user: 1001,
                                                    name: format!("{dom}."),
                                                    key: self_key,
                                                    addresses: vec!["100.64.0.1/32".into()],
                                                    ..Default::default()
                                                }),
                                                peers: vec![
                                                    WireNode {
                                                        id: 10,
                                                        user: 1001,
                                                        name: "kyle-mbp.tail.ts.net.".into(),
                                                        key: format!(
                                                            "nodekey:{}",
                                                            hex::encode(owner_peer_pub)
                                                        ),
                                                        addresses: vec!["100.64.0.10/32".into()],
                                                        ..Default::default()
                                                    },
                                                    WireNode {
                                                        id: 20,
                                                        user: 2002,
                                                        name: "stranger-pc.tail.ts.net.".into(),
                                                        key: format!(
                                                            "nodekey:{}",
                                                            hex::encode(foreign_peer_pub)
                                                        ),
                                                        addresses: vec!["100.64.0.20/32".into()],
                                                        ..Default::default()
                                                    },
                                                    WireNode {
                                                        id: 30,
                                                        user: 3003,
                                                        name: "ci-bot.tail.ts.net.".into(),
                                                        key: format!(
                                                            "nodekey:{}",
                                                            hex::encode(tagged_peer_pub)
                                                        ),
                                                        addresses: vec!["100.64.0.30/32".into()],
                                                        tags: vec!["tag:ci".into()],
                                                        ..Default::default()
                                                    },
                                                ],
                                                ..Default::default()
                                            };
                                            let frame = serde_json::to_vec(&mr).unwrap();
                                            let h = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n";
                                            let _ = ns.write_all(h.as_bytes());
                                            let _ =
                                                ns.write_all(&(frame.len() as u32).to_le_bytes());
                                            let _ = ns.write_all(&frame);
                                            let _ = ns.flush();
                                            // Hold stream briefly then close cleanly.
                                            thread::sleep(Duration::from_millis(50));
                                            return;
                                        }
                                        _ => return,
                                    }
                                }
                            }
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (
            format!("http://127.0.0.1:{}", addr.port()),
            dns_records,
            stop,
        )
    }

    struct DummyBackend;
    impl MuxBackend for DummyBackend {
        fn session_id(&self) -> String {
            "tailnet-test".into()
        }
        fn host_name(&self) -> String {
            "macros-test".into()
        }
        fn cwd(&self) -> String {
            "/tmp".into()
        }
        fn list_buffers(&self) -> Vec<BufferSummary> {
            vec![]
        }
        fn subscribe(
            &self,
            _: u64,
            _: BufferId,
            _: Option<u64>,
            _: Option<crate::mux::protocol::ViewportHint>,
        ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
            Ok(vec![])
        }
        fn read_buffer_bytes(
            &self,
            _: BufferId,
            _: usize,
            _: usize,
        ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
            Err((ErrorCode::BufferNotFound, "none".into()))
        }
        fn read_blob(&self, _: &str) -> Option<Vec<u8>> {
            None
        }
        fn handle_client_msg(&self, _: u64, _: &PeerPermissions, _: ClientMsg) -> Vec<ServerMsg> {
            vec![]
        }
        fn handle_term_input(&self, _: u64, _: &PeerPermissions, _: BufferId, _: &[u8]) {}
        fn on_client_disconnected(&self, _: u64) {}
        fn log(&self, _: String) {}
    }

    /// Drive a full peer WireGuard + DERP + smoltcp TCP `:443` + rustls HTTPS
    /// `GET /v1/session` request from `peer_key` (`peer_ip`) to the host (`100.64.0.1:443`)!
    fn peer_https_get_session(
        derp_url: &str,
        peer_key: &Keypair,
        peer_ip: Ipv4Addr,
        host_pub: [u8; 32],
        domain: &str,
        cert_fp: &str,
    ) -> String {
        let mut derp = DerpClient::connect(derp_url, peer_key, None).unwrap();
        // 1. WireGuard Type 1 -> Type 2 handshake over DERP (with retry like real WG).
        let (init, pkt1) = wg_initiate(peer_key.clone(), host_pub, 777).unwrap();
        derp.send_packet(&host_pub, &pkt1).unwrap();
        let mut last_send = std::time::Instant::now();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let resp_pkt = loop {
            if let Ok(Some((_, pkt))) = derp.poll_packet() {
                break pkt;
            }
            if last_send.elapsed() >= Duration::from_millis(250) {
                let _ = derp.send_packet(&host_pub, &pkt1);
                last_send = std::time::Instant::now();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "WG handshake response timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        let mut wg = wg_finish_initiator(init, &resp_pkt).unwrap();

        // 2. Drive client-side smoltcp TCP `:443` + rustls ClientConnection!
        let mut stack = TailnetTestClientStack::new(peer_ip, Ipv4Addr::new(100, 64, 0, 1), 443);
        let tls_cfg = client_tls_config(Some(cert_fp)).unwrap();
        let mut tls =
            ClientConnection::new(tls_cfg, ServerName::try_from(domain.to_string()).unwrap())
                .unwrap();

        let http_req =
            format!("GET /v1/session HTTP/1.1\r\nHost: {domain}\r\nConnection: close\r\n\r\n");
        let mut req_sent = false;
        let mut plaintext_resp = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(8);

        while std::time::Instant::now() < deadline {
            // Pull inbound DERP -> WG -> smoltcp.
            while let Ok(Some((_, wg_in))) = derp.poll_packet() {
                if let Ok(ip) = wg.decapsulate(&wg_in) {
                    stack.device.push_rx(ip);
                }
            }
            stack.poll();

            // Bridge smoltcp TCP socket <-> rustls ClientConnection.
            let sock = stack.sockets.get_mut::<TcpSocket>(stack.tcp_handle);
            if sock.may_recv() && sock.can_recv() {
                let mut rx_buf = Vec::new();
                let _ = sock.recv(|d| {
                    rx_buf.extend_from_slice(d);
                    (d.len(), ())
                });
                if !rx_buf.is_empty() {
                    let mut slice = &rx_buf[..];
                    while !slice.is_empty() {
                        tls.read_tls(&mut slice).unwrap();
                        tls.process_new_packets().unwrap();
                    }
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = tls.reader().read(&mut tmp) {
                        if n == 0 {
                            break;
                        }
                        plaintext_resp.extend_from_slice(&tmp[..n]);
                    }
                }
            }
            if sock.may_send() {
                if !req_sent && !tls.is_handshaking() {
                    let _ = tls.writer().write_all(http_req.as_bytes());
                    req_sent = true;
                }
                let mut tls_out = Vec::new();
                while tls.wants_write() {
                    if tls.write_tls(&mut tls_out).unwrap_or(0) == 0 {
                        break;
                    }
                }
                if !tls_out.is_empty() && sock.can_send() {
                    let _ = sock.send_slice(&tls_out);
                }
            }

            stack.poll();
            // Push outbound smoltcp IP -> WG -> DERP.
            while let Some(ip_out) = stack.device.pop_tx() {
                let wg_out = wg.encapsulate(&ip_out).unwrap();
                let _ = derp.send_packet(&host_pub, &wg_out);
            }

            let text = String::from_utf8_lossy(&plaintext_resp);
            if text.contains("\r\n\r\n") && (text.contains("}") || text.contains("403")) {
                return text.into_owned();
            }
            thread::sleep(Duration::from_millis(2));
        }
        let state = stack.sockets.get::<TcpSocket>(stack.tcp_handle).state();
        panic!(
            "timed out waiting for HTTPS response over Tailnet (tcp={state:?}, handshaking={}, req_sent={req_sent}, got: {})",
            tls.is_handshaking(),
            String::from_utf8_lossy(&plaintext_resp)
        );
    }

    #[test]
    fn offline_tailnet_end_to_end_noise_acme_wg_derp_smoltcp_and_owner_only_acl() {
        let domain = "macros-test.tail.ts.net";
        let owner_peer = Keypair::generate().unwrap();
        let foreign_peer = Keypair::generate().unwrap();
        let tagged_peer = Keypair::generate().unwrap();

        let (derp_url, derp_stop) = spawn_mock_derp();
        let (acme_url, cert_fp_cell, acme_stop) = spawn_mock_acme(domain);
        let (ctrl_url, dns_records, ctrl_stop) = spawn_mock_control(
            domain.to_string(),
            owner_peer.public,
            foreign_peer.public,
            tagged_peer.public,
        );

        let saw_auth_url = Arc::new(Mutex::new(None::<String>));
        let saw_auth_c = saw_auth_url.clone();
        let resolved_owner = Arc::new(Mutex::new(None::<(Option<u64>, Option<String>, bool)>));
        let resolved_owner_c = resolved_owner.clone();

        let tmp_dir = std::env::temp_dir().join(format!(
            "macros-tailnet-test-{}",
            crate::mux::random_hex(6).unwrap()
        ));

        let transport = Arc::new(TailnetTransport::start(TailnetConfig {
            hostname: "macros-test".into(),
            control_url: ctrl_url,
            auth_key: None,
            ephemeral: false,
            state_dir: tmp_dir.clone(),
            acme_directory: Some(acme_url),
            derp_url_override: Some(derp_url.clone()),
            pinned_control_fingerprint: None,
            open_browser_on_auth: false,
            on_status: Some(Arc::new(move |st| {
                if let TransportStatus::NeedsAuth { auth_url } = st {
                    *saw_auth_c.lock().unwrap() = Some(auth_url);
                }
            })),
            on_owner: Some(Arc::new(move |uid, login, tagged| {
                *resolved_owner_c.lock().unwrap() = Some((uid, login, tagged));
            })),
        }));

        // Wait until transport completes browser login + ACME DNS-01 + DERP connect -> Online!
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match transport.status() {
                TransportStatus::Online { fqdn, .. } => {
                    assert_eq!(fqdn, domain);
                    break;
                }
                TransportStatus::Error { message } => panic!("tailnet failed: {message}"),
                _ => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "tailnet did not reach Online"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }

        // Verify browser-login AuthURL fired AND ACME DNS-01 TXT was published!
        assert_eq!(
            saw_auth_url.lock().unwrap().as_deref(),
            Some("https://login.tailscale.com/a/mock-approve")
        );
        let txt = dns_records.lock().unwrap();
        assert_eq!(txt.len(), 1);
        assert_eq!(txt[0].0, format!("_acme-challenge.{domain}"));

        // Build OwnerOnly policy locked to the resolved owner (`kyle@example.com`, user 1001).
        let (owner_uid, owner_login, host_is_tagged) =
            resolved_owner.lock().unwrap().clone().unwrap();
        assert_eq!(owner_uid, Some(1001));
        assert_eq!(owner_login.as_deref(), Some("kyle@example.com"));
        assert!(!host_is_tagged);

        let host_pub = transport
            .netmap()
            .read()
            .unwrap()
            .self_node
            .as_ref()
            .unwrap()
            .key;

        let hub = Arc::new(MuxHub::new());
        let server = MuxServer::start(
            transport.clone(),
            AuthPolicy::OwnerOnly {
                owner_user_id: owner_uid,
                owner_login,
                host_is_tagged,
                bearer_token: None,
            },
            Arc::new(DummyBackend),
            hub,
        );

        let cert_fp = cert_fp_cell
            .lock()
            .unwrap()
            .clone()
            .expect("ACME should have issued leaf cert");

        // 1. Owner peer (`100.64.0.10`, user 1001) -> 200 OK!
        let resp_owner = peer_https_get_session(
            &derp_url,
            &owner_peer,
            Ipv4Addr::new(100, 64, 0, 10),
            host_pub,
            domain,
            &cert_fp,
        );
        assert!(
            resp_owner.starts_with("HTTP/1.1 200 OK") && resp_owner.contains("kyle@example.com"),
            "owner must be allowed: {resp_owner}"
        );

        // 2. Foreign user (`100.64.0.20`, user 2002) -> 403 Forbidden!
        let resp_foreign = peer_https_get_session(
            &derp_url,
            &foreign_peer,
            Ipv4Addr::new(100, 64, 0, 20),
            host_pub,
            domain,
            &cert_fp,
        );
        assert!(
            resp_foreign.starts_with("HTTP/1.1 403 Forbidden"),
            "foreign user must be rejected under OwnerOnly: {resp_foreign}"
        );

        // 3. Tagged device (`100.64.0.30`, `tagged-devices`) -> 403 Forbidden!
        let resp_tagged = peer_https_get_session(
            &derp_url,
            &tagged_peer,
            Ipv4Addr::new(100, 64, 0, 30),
            host_pub,
            domain,
            &cert_fp,
        );
        assert!(
            resp_tagged.starts_with("HTTP/1.1 403 Forbidden"),
            "tagged device must be rejected under OwnerOnly: {resp_tagged}"
        );

        server.stop("test done");
        derp_stop.store(true, Ordering::SeqCst);
        acme_stop.store(true, Ordering::SeqCst);
        ctrl_stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
