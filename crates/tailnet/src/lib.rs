//! Pure-Rust userspace Tailscale device transport (`TailnetTransport`).
//!
//! Registers a dedicated standalone Tailscale device node (`<host>.<tailnet>.ts.net`),
//! notifies the caller with browser-login approval URLs, provisions automatic
//! Let's Encrypt `*.ts.net` HTTPS certificates via RFC 8555 ACME DNS-01
//! (`/machine/set-dns`), runs WireGuard + DERP v2 relay + dual-stack `smoltcp`
//! `:443` in userspace, resolves connecting peers via `NetmapState::whois_by_ip`,
//! and yields TLS-terminated [`TailnetConn`] streams.
//!
//! Zero Go toolchain, zero CGO, zero `aws-lc-rs` (uses `rustls` with `ring`).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use rustls::ServerConfig;

pub mod acme;
pub mod control;
pub mod dataplane;
pub mod fs;
pub mod http;
pub mod noise;
pub mod tls;
pub mod types;

pub use types::{AuthMethod, PeerIdentity, TailnetConn, TailnetStream, TransportStatus};

use acme::{
    HotCertResolver, issue_cert_dns01_with_account_dir, load_cached_cert, save_cached_cert,
};
use control::{
    NetmapState, TailnetProfile, Ts2021H2Client, fetch_and_apply_map_stream,
    fetch_control_public_key, publish_acme_txt, publish_preferred_derp, register_device,
};
use dataplane::{DerpClient, TailnetDataPlane};

/// Callback invoked whenever [`TailnetTransport`]'s status changes (e.g.
/// `NeedsAuth`, `ProvisioningCert`, `Online`, `Error`).
pub type StatusCallback = Arc<dyn Fn(TransportStatus) + Send + Sync>;

/// Callback invoked once `SelfNode` is learned from `/machine/map`, supplying
/// `(owner_user_id, owner_login, host_is_tagged)` so the caller can enforce
/// owner-only access control (fail-closed on `tagged-devices`).
pub type OwnerCallback = Arc<dyn Fn(Option<u64>, Option<String>, bool) + Send + Sync>;

/// Optional callback invoked when Tailscale requires interactive browser login
/// approval (receives the `AuthURL` string).
pub type AuthUrlCallback = Arc<dyn Fn(&str) + Send + Sync>;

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
    pub on_auth_url: Option<AuthUrlCallback>,
    pub on_status: Option<StatusCallback>,
    pub on_owner: Option<OwnerCallback>,
}

impl Default for TailnetConfig {
    fn default() -> Self {
        Self {
            hostname: "tailnet-node".into(),
            control_url: "https://controlplane.tailscale.com".into(),
            auth_key: None,
            ephemeral: false,
            state_dir: std::env::temp_dir().join("tailnet"),
            acme_directory: None,
            derp_url_override: None,
            pinned_control_fingerprint: None,
            on_auth_url: None,
            on_status: None,
            on_owner: None,
        }
    }
}

/// Pure-Rust standalone Tailscale device transport yielding TLS-terminated
/// [`TailnetConn`] streams on `:443`.
pub struct TailnetTransport {
    status: Arc<RwLock<TransportStatus>>,
    authority: Arc<RwLock<String>>,
    accept_rx: Mutex<Receiver<TailnetConn>>,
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
            .name(format!("tailnet-{}", cfg.hostname))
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

    pub fn status(&self) -> TransportStatus {
        self.status.read().unwrap().clone()
    }

    pub fn authority(&self) -> String {
        self.authority.read().unwrap().clone()
    }

    pub fn netmap(&self) -> Arc<RwLock<NetmapState>> {
        self.netmap.clone()
    }

    pub fn cert_resolver(&self) -> Arc<HotCertResolver> {
        self.cert_resolver.clone()
    }

    pub fn accept(&self) -> io::Result<TailnetConn> {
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
                    if self.stop.load(Ordering::SeqCst) {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "tailnet transport stopped",
                        ));
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "tailnet not ready",
                    ));
                }
            }
        }
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for TailnetTransport {
    fn drop(&mut self) {
        self.shutdown();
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

fn fail_status(slot: &Arc<RwLock<TransportStatus>>, cb: &Option<StatusCallback>, message: String) {
    set_status(slot, cb, TransportStatus::Error { message });
}

fn select_local_addrs_and_derp(
    cfg: &TailnetConfig,
    netmap: &Arc<RwLock<NetmapState>>,
) -> (Ipv4Addr, Option<Ipv6Addr>, u16, String, Option<String>) {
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
    if let Some(ov) = &cfg.derp_url_override {
        let rid = nm.derp_regions.keys().copied().min().unwrap_or(900);
        return (v4, v6, rid, ov.clone(), Some("custom".to_string()));
    }
    let mut regions: Vec<_> = nm.derp_regions.values().collect();
    regions.sort_by_key(|r| r.region_id);
    let (region_id, url, region_code) = regions
        .into_iter()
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
                r.region_id,
                format!("https://{host}:{port}"),
                Some(r.region_code.clone()),
            ))
        })
        .unwrap_or_else(|| {
            (
                1,
                "https://derp1.tailscale.com:443".into(),
                Some("nyc".into()),
            )
        });
    (v4, v6, region_id, url, region_code)
}

fn provision_tls_config(
    cfg: &TailnetConfig,
    profile: &TailnetProfile,
    control_client: &Ts2021H2Client,
    domain: &str,
    cert_resolver: &Arc<HotCertResolver>,
) -> Result<Arc<ServerConfig>, String> {
    let certs_dir = profile.certs_dir();
    let (cert_pem, key_pem) = if !cfg.ephemeral
        && let Some(cached) = load_cached_cert(&certs_dir, domain)
    {
        cached
    } else {
        let acct_dir = (!cfg.ephemeral).then_some(certs_dir.as_path());
        let pair = issue_cert_dns01_with_account_dir(
            cfg.acme_directory.as_deref(),
            acct_dir,
            domain,
            |dom, txt| publish_acme_txt(control_client, profile, dom, txt),
        )
        .map_err(|e| format!("HTTPS certificate provisioning failed for {domain}: {e}"))?;
        if !cfg.ephemeral {
            let _ = save_cached_cert(&certs_dir, domain, &pair.0, &pair.1);
        }
        pair
    };

    cert_resolver
        .update_from_pem(&cert_pem, &key_pem)
        .map_err(|e| format!("load TLS certificate failed: {e}"))?;

    ServerConfig::builder_with_provider(tls::crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS versions: {e}"))
        .map(|b| {
            Arc::new(
                b.with_no_client_auth()
                    .with_cert_resolver(cert_resolver.clone()),
            )
        })
}

fn spawn_map_watcher(
    cfg: &TailnetConfig,
    profile: &TailnetProfile,
    server_pub: [u8; 32],
    initial_client: Ts2021H2Client,
    netmap: Arc<RwLock<NetmapState>>,
    preferred_derp: u16,
    stop: Arc<AtomicBool>,
) {
    let ctrl_url = cfg.control_url.clone();
    let pinned_fp = cfg.pinned_control_fingerprint.clone();
    let prof_watch = profile.clone_unlocked();
    let _ = thread::Builder::new()
        .name("tailnet-mapwatch".into())
        .spawn(move || {
            let mut client = initial_client;
            while !stop.load(Ordering::SeqCst) {
                if fetch_and_apply_map_stream(&client, &prof_watch, &netmap, preferred_derp, None)
                    .is_err()
                {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_secs(2));
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(reconnected) = Ts2021H2Client::connect(
                        &ctrl_url,
                        prof_watch.machine_key.clone(),
                        server_pub,
                        pinned_fp.as_deref(),
                        stop.clone(),
                    ) {
                        client = reconnected;
                    }
                }
            }
        });
}

fn run_tailnet_lifecycle(
    cfg: TailnetConfig,
    status: Arc<RwLock<TransportStatus>>,
    authority: Arc<RwLock<String>>,
    netmap: Arc<RwLock<NetmapState>>,
    cert_resolver: Arc<HotCertResolver>,
    accept_tx: Sender<TailnetConn>,
    stop: Arc<AtomicBool>,
) {
    let profile = match TailnetProfile::open(&cfg.state_dir, &cfg.hostname, cfg.ephemeral) {
        Ok(p) => p,
        Err(e) => {
            fail_status(&status, &cfg.on_status, e);
            return;
        }
    };
    if stop.load(Ordering::SeqCst) {
        return;
    }

    let server_pub =
        match fetch_control_public_key(&cfg.control_url, cfg.pinned_control_fingerprint.as_deref())
        {
            Ok(k) => k,
            Err(e) => {
                fail_status(&status, &cfg.on_status, format!("control /key failed: {e}"));
                return;
            }
        };
    if stop.load(Ordering::SeqCst) {
        return;
    }

    let control_client = match Ts2021H2Client::connect(
        &cfg.control_url,
        profile.machine_key.clone(),
        server_pub,
        cfg.pinned_control_fingerprint.as_deref(),
        stop.clone(),
    ) {
        Ok(c) => c,
        Err(e) => {
            fail_status(
                &status,
                &cfg.on_status,
                format!("TS2021 Noise+H2 handshake failed: {e}"),
            );
            return;
        }
    };

    let reg_res = register_device(
        &control_client,
        &profile,
        cfg.auth_key.as_deref(),
        &stop,
        |auth_url| {
            set_status(
                &status,
                &cfg.on_status,
                TransportStatus::NeedsAuth {
                    auth_url: auth_url.to_string(),
                },
            );
            if let Some(cb) = &cfg.on_auth_url {
                cb(auth_url);
            }
        },
    );
    if let Err(e) = reg_res {
        if !stop.load(Ordering::SeqCst) {
            fail_status(
                &status,
                &cfg.on_status,
                format!("Tailscale device registration failed: {e}"),
            );
        }
        return;
    }
    if stop.load(Ordering::SeqCst) {
        return;
    }

    if let Err(e) = fetch_and_apply_map_stream(&control_client, &profile, &netmap, 0, Some(1)) {
        if !stop.load(Ordering::SeqCst) {
            fail_status(
                &status,
                &cfg.on_status,
                format!("Tailscale netmap fetch failed: {e}"),
            );
        }
        return;
    }

    let (owner_uid, owner_login, is_tagged) = netmap.read().unwrap().self_owner();
    if let Some(on_owner) = &cfg.on_owner {
        on_owner(owner_uid, owner_login, is_tagged);
    }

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

    let tls_cfg =
        match provision_tls_config(&cfg, &profile, &control_client, &domain, &cert_resolver) {
            Ok(c) => c,
            Err(e) => {
                if !stop.load(Ordering::SeqCst) {
                    fail_status(&status, &cfg.on_status, e);
                }
                return;
            }
        };
    if stop.load(Ordering::SeqCst) {
        return;
    }

    let (local_v4, local_v6, preferred_derp, derp_url, derp_region) =
        select_local_addrs_and_derp(&cfg, &netmap);

    // Publish our chosen `PreferredDERP` via a non-streaming `/machine/map`
    // update (Tailscale ignores `Hostinfo` on streaming map requests >= v68).
    let _ = publish_preferred_derp(&control_client, &profile, &netmap, preferred_derp);

    spawn_map_watcher(
        &cfg,
        &profile,
        server_pub,
        control_client,
        netmap.clone(),
        preferred_derp,
        stop.clone(),
    );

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
                    fail_status(&status, &cfg.on_status, format!("DERP connect failed: {e}"));
                    return;
                }
                thread::sleep(Duration::from_secs(2));
            }
        }
    }
    set_status(&status, &cfg.on_status, TransportStatus::Disconnected);
}
