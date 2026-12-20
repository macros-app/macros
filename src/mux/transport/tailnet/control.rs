//! Pure-Rust Tailscale TS2021 control-plane client, persistent node identity
//! profiles, incremental `NetmapState`, `WhoIs` peer identity resolver, and
//! `/machine/set-dns` ACME DNS-01 publisher.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use serde::{Deserialize, Serialize};

use super::noise::{Keypair, Ts2021NoiseStream};
use crate::mux::client::parse_endpoint;
use crate::mux::config::write_json_atomic;
use crate::mux::transport::local_https::client_tls_config;
use crate::mux::transport::{AuthMethod, PeerIdentity};

/// Tailscale control capability version advertised during TS2021 negotiation.
pub const TS2021_CAP_VER: u32 = 106;

// ── Persistent node profile (machine/node/disco keys + filelock) ────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredIdentity {
    machine_secret_hex: String,
    node_secret_hex: String,
    disco_secret_hex: String,
    hostname: String,
}

/// RAII lockfile guard preventing two Macros processes from fighting over the
/// same persistent Tailscale device profile (`tailnet.lock`).
#[derive(Debug)]
struct ProfileLock {
    path: PathBuf,
}

impl ProfileLock {
    fn acquire(path: PathBuf) -> Result<Self, String> {
        let content = format!("{}\n", std::process::id());
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                let _ = f.write_all(content.as_bytes());
                Ok(Self { path })
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Check if the owning PID is still alive; if stale, take over.
                if let Ok(raw) = std::fs::read_to_string(&path)
                    && let Ok(pid) = raw.trim().parse::<u32>()
                    && !pid_is_alive(pid)
                {
                    let _ = std::fs::remove_file(&path);
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .map_err(|err| format!("re-acquire {}: {err}", path.display()))?;
                    let _ = f.write_all(content.as_bytes());
                    return Ok(Self { path });
                }
                Err(format!(
                    "Tailscale profile lock {} is held by another Macros process — use --mux-name or --mux-ephemeral",
                    path.display()
                ))
            }
            Err(e) => Err(format!("lock {}: {e}", path.display())),
        }
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn pid_is_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    #[cfg(unix)]
    {
        // SAFETY: `kill(pid, 0)` only checks whether the process exists without sending a signal.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Persistent (or ephemeral) cryptographic identity for one Macros Tailscale device.
#[derive(Debug)]
pub struct TailnetProfile {
    pub profile_dir: PathBuf,
    pub hostname: String,
    pub machine_key: Keypair,
    pub node_key: Keypair,
    pub disco_key: Keypair,
    pub ephemeral: bool,
    _lock: Option<ProfileLock>,
}

impl TailnetProfile {
    /// Load or create a persistent profile under `<state_dir>/mux/profiles/<name>/`,
    /// acquiring an exclusive lockfile to prevent two Macros processes from
    /// fighting over the same Tailscale node key. When `ephemeral` is true, fresh
    /// keys are generated in memory without writing to disk.
    pub fn open(state_dir: &Path, hostname: &str, ephemeral: bool) -> Result<Self, String> {
        let clean = sanitize_profile_name(hostname);
        let profile_dir = state_dir.join("profiles").join(&clean);
        if ephemeral {
            return Ok(Self {
                profile_dir,
                hostname: clean,
                machine_key: Keypair::generate()?,
                node_key: Keypair::generate()?,
                disco_key: Keypair::generate()?,
                ephemeral: true,
                _lock: None,
            });
        }

        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("create profile dir {}: {e}", profile_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700));
        }

        let lock = ProfileLock::acquire(profile_dir.join("tailnet.lock"))?;

        let id_path = profile_dir.join("identity.json");
        if let Ok(raw) = std::fs::read_to_string(&id_path)
            && let Ok(stored) = serde_json::from_str::<StoredIdentity>(&raw)
            && let (Ok(ms), Ok(ns), Ok(ds)) = (
                decode_key32(&stored.machine_secret_hex),
                decode_key32(&stored.node_secret_hex),
                decode_key32(&stored.disco_secret_hex),
            )
        {
            return Ok(Self {
                profile_dir,
                hostname: clean,
                machine_key: Keypair::from_secret(ms),
                node_key: Keypair::from_secret(ns),
                disco_key: Keypair::from_secret(ds),
                ephemeral: false,
                _lock: Some(lock),
            });
        }

        let machine_key = Keypair::generate()?;
        let node_key = Keypair::generate()?;
        let disco_key = Keypair::generate()?;
        let stored = StoredIdentity {
            machine_secret_hex: hex::encode(machine_key.secret),
            node_secret_hex: hex::encode(node_key.secret),
            disco_secret_hex: hex::encode(disco_key.secret),
            hostname: clean.clone(),
        };
        write_json_atomic(&id_path, &stored)?;
        Ok(Self {
            profile_dir,
            hostname: clean,
            machine_key,
            node_key,
            disco_key,
            ephemeral: false,
            _lock: Some(lock),
        })
    }

    pub fn node_key_str(&self) -> String {
        format!("nodekey:{}", hex::encode(self.node_key.public))
    }

    pub fn disco_key_str(&self) -> String {
        format!("discokey:{}", hex::encode(self.disco_key.public))
    }

    pub fn certs_dir(&self) -> PathBuf {
        self.profile_dir.join("certs")
    }

    pub fn clone_unlocked(&self) -> Self {
        Self {
            profile_dir: self.profile_dir.clone(),
            hostname: self.hostname.clone(),
            machine_key: self.machine_key.clone(),
            node_key: self.node_key.clone(),
            disco_key: self.disco_key.clone(),
            ephemeral: true,
            _lock: None,
        }
    }
}

fn sanitize_profile_name(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        "macros".to_string()
    } else {
        clean
    }
}

pub fn decode_key32(hex_or_prefixed: &str) -> Result<[u8; 32], String> {
    let stripped = hex_or_prefixed
        .split_once(':')
        .map_or(hex_or_prefixed, |(_, rest)| rest);
    let bytes = hex::decode(stripped).map_err(|e| format!("invalid hex key: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!("expected 32-byte key, got {}", bytes.len()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

// ── Tailscale Control JSON Wire Structures ──────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ControlKeyResponse {
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub legacy_public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Hostinfo {
    pub hostname: String,
    #[serde(rename = "OS")]
    pub os: String,
    pub backend_log_id: String,
    #[serde(default)]
    pub request_tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RegisterRequest {
    pub version: u32,
    pub node_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<RegisterAuth>,
    pub hostinfo: Hostinfo,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RegisterAuth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RegisterResponse {
    #[serde(default)]
    pub user: Option<UserProfile>,
    #[serde(default)]
    pub login: Option<serde_json::Value>,
    #[serde(default)]
    pub node_key_expired: bool,
    #[serde(default)]
    pub machine_authorized: bool,
    #[serde(default)]
    pub auth_url: String,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MapRequest {
    pub capability_version: u32,
    pub node_key: String,
    pub disco_key: String,
    #[serde(default)]
    pub endpoints: Vec<String>,
    pub stream: bool,
    pub hostinfo: Hostinfo,
    #[serde(default)]
    pub compress: String,
    #[serde(default)]
    pub keep_alive: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserProfile {
    #[serde(rename = "ID", default)]
    pub id: u64,
    #[serde(default)]
    pub login_name: String,
    #[serde(default)]
    pub display_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WireNode {
    #[serde(rename = "ID", default)]
    pub id: u64,
    #[serde(default)]
    pub user: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub disco_key: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub endpoints: Vec<String>,
    #[serde(rename = "DERP", default)]
    pub derp: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub key_expiry: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpNode {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "RegionID", default)]
    pub region_id: u16,
    #[serde(default)]
    pub host_name: String,
    #[serde(rename = "IPv4", default)]
    pub ipv4: String,
    #[serde(rename = "DERPPort", default)]
    pub derp_port: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpRegion {
    #[serde(rename = "RegionID", default)]
    pub region_id: u16,
    #[serde(default)]
    pub region_code: String,
    #[serde(default)]
    pub region_name: String,
    #[serde(default)]
    pub nodes: Vec<DerpNode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpMap {
    #[serde(default)]
    pub regions: HashMap<String, DerpRegion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DnsConfig {
    #[serde(default)]
    pub cert_domains: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MapResponse {
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default)]
    pub node: Option<WireNode>,
    #[serde(default)]
    pub peers: Vec<WireNode>,
    #[serde(default)]
    pub peers_changed: Vec<WireNode>,
    #[serde(default)]
    pub peers_removed: Vec<u64>,
    #[serde(default)]
    pub user_profiles: Vec<UserProfile>,
    #[serde(rename = "DERPMap", default)]
    pub derp_map: Option<DerpMap>,
    #[serde(default)]
    pub domain: String,
    #[serde(rename = "DNSConfig", default)]
    pub dns_config: Option<DnsConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SetDnsRequest {
    pub version: u32,
    pub node_key: String,
    pub name: String,
    pub value: String,
    #[serde(rename = "Type")]
    pub record_type: String,
}

// ── Incremental NetmapState & WhoIs Resolver ────────────────────────────────

/// Parsed peer/self node entry held in [`NetmapState`].
#[derive(Debug, Clone)]
pub struct ParsedNode {
    pub id: u64,
    pub user_id: u64,
    pub name: String,
    pub key: [u8; 32],
    pub addresses: Vec<IpAddr>,
    pub endpoints: Vec<String>,
    pub tags: Vec<String>,
    pub is_tagged: bool,
}

impl ParsedNode {
    fn from_wire(w: &WireNode) -> Option<Self> {
        let key = decode_key32(&w.key).ok()?;
        let addresses = w
            .addresses
            .iter()
            .filter_map(|cidr| cidr.split('/').next()?.parse::<IpAddr>().ok())
            .collect();
        let is_tagged = !w.tags.is_empty();
        Some(Self {
            id: w.id,
            user_id: w.user,
            name: w.name.trim_end_matches('.').to_string(),
            key,
            addresses,
            endpoints: w.endpoints.clone(),
            tags: w.tags.clone(),
            is_tagged,
        })
    }
}

/// Live Tailnet network map updated incrementally by `/machine/map` responses.
#[derive(Debug, Default, Clone)]
pub struct NetmapState {
    pub self_node: Option<ParsedNode>,
    pub peers: HashMap<u64, ParsedNode>,
    pub peer_by_ip: HashMap<IpAddr, u64>,
    pub peer_by_key: HashMap<[u8; 32], u64>,
    pub user_profiles: HashMap<u64, UserProfile>,
    pub derp_regions: HashMap<u16, DerpRegion>,
    pub domain: String,
    pub cert_domains: Vec<String>,
}

impl NetmapState {
    /// Apply either a full initial `MapResponse` or an incremental delta patch.
    pub fn apply(&mut self, resp: MapResponse) {
        if resp.keep_alive {
            return;
        }
        if !resp.domain.is_empty() {
            self.domain = resp.domain;
        }
        if let Some(dns) = resp.dns_config
            && !dns.cert_domains.is_empty()
        {
            self.cert_domains = dns.cert_domains;
        }
        if let Some(dm) = resp.derp_map {
            self.derp_regions.clear();
            for region in dm.regions.into_values() {
                self.derp_regions.insert(region.region_id, region);
            }
        }
        for up in resp.user_profiles {
            self.user_profiles.insert(up.id, up);
        }
        if let Some(node) = resp.node
            && let Some(parsed) = ParsedNode::from_wire(&node)
        {
            self.self_node = Some(parsed);
        }
        if !resp.peers.is_empty() {
            // Full peer list replacement.
            self.peers.clear();
            for p in &resp.peers {
                if let Some(parsed) = ParsedNode::from_wire(p) {
                    self.peers.insert(parsed.id, parsed);
                }
            }
            self.rebuild_indexes();
        }
        if !resp.peers_changed.is_empty() || !resp.peers_removed.is_empty() {
            for id in resp.peers_removed {
                self.peers.remove(&id);
            }
            for p in &resp.peers_changed {
                if let Some(parsed) = ParsedNode::from_wire(p) {
                    self.peers.insert(parsed.id, parsed);
                }
            }
            self.rebuild_indexes();
        }
    }

    fn rebuild_indexes(&mut self) {
        self.peer_by_ip.clear();
        self.peer_by_key.clear();
        for (id, p) in &self.peers {
            self.peer_by_key.insert(p.key, *id);
            for ip in &p.addresses {
                self.peer_by_ip.insert(*ip, *id);
            }
        }
    }

    /// Resolve a connecting Tailnet peer IP to a [`PeerIdentity`] (`WhoIs`)
    /// used by `AuthPolicy::OwnerOnly` (with fail-closed tagged-devices check)
    /// and `AuthPolicy::TailnetAllowlist`.
    pub fn whois_by_ip(&self, ip: IpAddr, port: u16) -> PeerIdentity {
        let remote_addr = SocketAddr::new(ip, port);
        let Some(&peer_id) = self.peer_by_ip.get(&ip) else {
            return PeerIdentity::local(remote_addr);
        };
        let Some(peer) = self.peers.get(&peer_id) else {
            return PeerIdentity::local(remote_addr);
        };
        let login = self
            .user_profiles
            .get(&peer.user_id)
            .map(|u| u.login_name.clone())
            .filter(|s| !s.is_empty());
        let is_tagged = peer.is_tagged
            || login
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("tagged-devices"));
        PeerIdentity {
            remote_addr,
            tailnet_user: login,
            tailnet_user_id: Some(peer.user_id),
            is_tagged_device: is_tagged,
            tailnet_node: Some(peer.name.clone()),
            tailnet_tags: peer.tags.clone(),
            auth_method: AuthMethod::TailnetWhoIs,
        }
    }

    /// Return our primary `*.ts.net` certificate domain (from `DNSConfig.CertDomains`
    /// or `SelfNode.Name`), if HTTPS certificates are enabled on the tailnet.
    pub fn primary_cert_domain(&self) -> Option<String> {
        if let Some(d) = self.cert_domains.first()
            && !d.trim().is_empty()
        {
            return Some(d.trim_end_matches('.').to_string());
        }
        None
    }

    /// Owner identity of `SelfNode` (`(user_id, login, is_tagged)`).
    pub fn self_owner(&self) -> (Option<u64>, Option<String>, bool) {
        let Some(me) = &self.self_node else {
            return (None, None, false);
        };
        let login = self
            .user_profiles
            .get(&me.user_id)
            .map(|u| u.login_name.clone())
            .filter(|s| !s.is_empty());
        let tagged = me.is_tagged
            || login
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("tagged-devices"));
        (Some(me.user_id), login, tagged)
    }
}

// ── Underlying transport stream (TLS for prod, plain TCP for http:// mocks) ─

pub enum ControlRawStream {
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    Plain(TcpStream),
}

impl Read for ControlRawStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.read(buf),
            Self::Plain(s) => s.read(buf),
        }
    }
}

impl Write for ControlRawStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.write(buf),
            Self::Plain(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tls(s) => s.flush(),
            Self::Plain(s) => s.flush(),
        }
    }
}

fn open_control_stream(
    control_url: &str,
    pinned_fingerprint: Option<&str>,
    timeout: Duration,
) -> Result<(ControlRawStream, String, String), String> {
    let is_plain = control_url.trim().starts_with("http://");
    let ep = parse_endpoint(control_url)?;
    let addr = (ep.host.as_str(), ep.port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {}:{}: {e}", ep.host, ep.port))?
        .next()
        .ok_or_else(|| format!("no address for {}:{}", ep.host, ep.port))?;
    let tcp = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect {}:{}: {e}", ep.host, ep.port))?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(timeout));
    let _ = tcp.set_write_timeout(Some(timeout));
    let host_header = if ep.port == 443 || (is_plain && ep.port == 80) {
        ep.host.clone()
    } else {
        format!("{}:{}", ep.host, ep.port)
    };
    if is_plain {
        Ok((ControlRawStream::Plain(tcp), host_header, ep.base_path))
    } else {
        let tls_cfg = client_tls_config(pinned_fingerprint)?;
        let sni = ServerName::try_from(ep.host.clone())
            .or_else(|_| ServerName::try_from("localhost".to_string()))
            .map_err(|e| format!("invalid SNI: {e}"))?;
        let conn =
            ClientConnection::new(tls_cfg, sni).map_err(|e| format!("TLS client init: {e}"))?;
        let mut s = StreamOwned::new(conn, tcp);
        while s.conn.is_handshaking() {
            s.conn
                .complete_io(&mut s.sock)
                .map_err(|e| format!("TLS handshake: {e}"))?;
        }
        Ok((
            ControlRawStream::Tls(Box::new(s)),
            host_header,
            ep.base_path,
        ))
    }
}

/// Fetch the Tailscale control server's Curve25519 Noise public key via `GET /key?v=<capver>`.
pub fn fetch_control_public_key(
    control_url: &str,
    pinned_fingerprint: Option<&str>,
) -> Result<[u8; 32], String> {
    let (mut stream, host, base_path) =
        open_control_stream(control_url, pinned_fingerprint, Duration::from_secs(15))?;
    let req = format!(
        "GET {base_path}/key?v={TS2021_CAP_VER} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write /key request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader
        .read_line(&mut status)
        .map_err(|e| format!("read /key status: {e}"))?;
    if !status.contains(" 200 ") {
        return Err(format!("GET /key failed: {}", status.trim()));
    }
    let mut content_len = None;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read /key header: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = Vec::new();
    if let Some(cl) = content_len {
        body.resize(cl, 0);
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("read /key body: {e}"))?;
    } else {
        let _ = reader.read_to_end(&mut body);
    }
    let resp: ControlKeyResponse =
        serde_json::from_slice(&body).map_err(|e| format!("parse /key JSON: {e}"))?;
    let raw_key = if !resp.public_key.is_empty() {
        resp.public_key
    } else {
        resp.legacy_public_key
    };
    decode_key32(&raw_key)
}

/// Open a TS2021 Noise_IK encrypted stream over `POST /ts2021` (`Upgrade: tailscale-control-protocol`).
pub fn connect_ts2021_noise(
    control_url: &str,
    machine_key: Keypair,
    server_public_key: [u8; 32],
    pinned_fingerprint: Option<&str>,
) -> Result<(Ts2021NoiseStream<ControlRawStream>, String), String> {
    let (mut stream, host, base_path) =
        open_control_stream(control_url, pinned_fingerprint, Duration::from_secs(30))?;
    let req = format!(
        "POST {base_path}/ts2021 HTTP/1.1\r\n\
         Host: {host}\r\n\
         Upgrade: tailscale-control-protocol\r\n\
         Connection: Upgrade\r\n\
         X-Tailscale-Challenge: ts2021\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write /ts2021 upgrade: {e}"))?;

    // Read HTTP 101 Switching Protocols response headers byte-by-byte so we don't
    // over-read the first Noise frame into a BufReader!
    let head = read_http_head_exact(&mut stream)?;
    if !head.starts_with("HTTP/1.1 101") {
        let first = head.lines().next().unwrap_or("");
        return Err(format!("TS2021 upgrade rejected: {first}"));
    }

    let noise = Ts2021NoiseStream::connect(stream, machine_key, server_public_key)?;
    Ok((noise, host))
}

fn read_http_head_exact<R: Read>(r: &mut R) -> Result<String, String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < 16 * 1024 {
        r.read_exact(&mut byte)
            .map_err(|e| format!("read HTTP upgrade response: {e}"))?;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            return String::from_utf8(buf).map_err(|e| format!("non-UTF8 HTTP headers: {e}"));
        }
    }
    Err("HTTP upgrade headers exceeded 16 KiB".into())
}

/// Send one JSON POST inside an established TS2021 Noise stream using HTTP/1.1
/// framing (compatible with both mock servers and H2/HTTP control bridges) and
/// decode the JSON response.
pub fn noise_post_json<S: Read + Write, Req: Serialize, Resp: for<'de> Deserialize<'de>>(
    stream: &mut Ts2021NoiseStream<S>,
    host: &str,
    path: &str,
    payload: &Req,
) -> Result<Resp, String> {
    let body = serde_json::to_vec(payload).map_err(|e| format!("serialize {path}: {e}"))?;
    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(&body))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write {path}: {e}"))?;

    let head = read_http_head_exact(stream)?;
    let status_line = head.lines().next().unwrap_or("");
    let content_len = head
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
    let mut resp_body = vec![0u8; content_len];
    if content_len > 0 {
        stream
            .read_exact(&mut resp_body)
            .map_err(|e| format!("read {path} body: {e}"))?;
    }
    if !status_line.contains(" 200 ") {
        return Err(format!(
            "POST {path} failed ({status_line}): {}",
            String::from_utf8_lossy(&resp_body)
        ));
    }
    serde_json::from_slice(&resp_body).map_err(|e| format!("parse {path} response: {e}"))
}

/// Perform device registration via `/machine/register`, invoking `on_auth_url`
/// if Tailscale requires interactive browser approval (`AuthURL`).
pub fn register_device<S, F>(
    stream: &mut Ts2021NoiseStream<S>,
    host: &str,
    profile: &TailnetProfile,
    auth_key: Option<&str>,
    mut on_auth_url: F,
) -> Result<RegisterResponse, String>
where
    S: Read + Write,
    F: FnMut(&str),
{
    let req = RegisterRequest {
        version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        auth: auth_key.filter(|k| !k.is_empty()).map(|k| RegisterAuth {
            auth_key: Some(k.to_string()),
        }),
        hostinfo: Hostinfo {
            hostname: profile.hostname.clone(),
            os: std::env::consts::OS.to_string(),
            backend_log_id: format!("macros-{}", profile.hostname),
            request_tags: Vec::new(),
        },
        ephemeral: profile.ephemeral,
        followup: None,
    };

    let mut resp: RegisterResponse = noise_post_json(stream, host, "/machine/register", &req)?;
    if !resp.error.is_empty() {
        return Err(format!("control register error: {}", resp.error));
    }
    if !resp.auth_url.is_empty() && !resp.machine_authorized {
        on_auth_url(&resp.auth_url);
        // Poll with `Followup` set to `AuthURL` until the user approves in the browser.
        let mut follow = req;
        follow.auth = None;
        follow.followup = Some(resp.auth_url.clone());
        resp = noise_post_json(stream, host, "/machine/register", &follow)?;
        if !resp.error.is_empty() {
            return Err(format!("control register followup error: {}", resp.error));
        }
    }
    if resp.node_key_expired {
        return Err("node key expired — re-authentication required".into());
    }
    Ok(resp)
}

/// Stream length-prefixed `MapResponse` frames from `/machine/map`, supporting
/// both plain JSON and `zstd`-compressed frames (`ruzstd`), updating `netmap`.
pub fn fetch_and_apply_map_stream<S: Read + Write>(
    stream: &mut Ts2021NoiseStream<S>,
    host: &str,
    profile: &TailnetProfile,
    netmap: &Arc<RwLock<NetmapState>>,
    max_frames: Option<usize>,
) -> Result<(), String> {
    let req = MapRequest {
        capability_version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        disco_key: profile.disco_key_str(),
        endpoints: Vec::new(),
        stream: true,
        hostinfo: Hostinfo {
            hostname: profile.hostname.clone(),
            os: std::env::consts::OS.to_string(),
            backend_log_id: format!("macros-{}", profile.hostname),
            request_tags: Vec::new(),
        },
        compress: "zstd".to_string(),
        keep_alive: true,
    };
    let body = serde_json::to_vec(&req).map_err(|e| format!("serialize /machine/map: {e}"))?;
    let http = format!(
        "POST /machine/map HTTP/1.1\r\n\
         Host: {host}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(http.as_bytes())
        .and_then(|_| stream.write_all(&body))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write /machine/map: {e}"))?;

    let head = read_http_head_exact(stream)?;
    let status = head.lines().next().unwrap_or("");
    if !status.contains(" 200 ") {
        return Err(format!("POST /machine/map failed: {status}"));
    }

    let mut count = 0usize;
    loop {
        if let Some(limit) = max_frames
            && count >= limit
        {
            break;
        }
        let mut len_buf = [0u8; 4];
        match stream.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("read map frame length: {e}")),
        }
        let frame_len = u32::from_le_bytes(len_buf) as usize;
        if frame_len == 0 || frame_len > 32 * 1024 * 1024 {
            return Err(format!("invalid map frame length: {frame_len}"));
        }
        let mut payload = vec![0u8; frame_len];
        stream
            .read_exact(&mut payload)
            .map_err(|e| format!("read map frame payload: {e}"))?;

        let json_bytes = maybe_decompress_zstd(&payload)?;
        let msg: MapResponse =
            serde_json::from_slice(&json_bytes).map_err(|e| format!("parse MapResponse: {e}"))?;
        netmap.write().unwrap().apply(msg);
        count += 1;
    }
    Ok(())
}

/// Publish an ACME DNS-01 `_acme-challenge.<domain>` TXT record via Tailscale's `/machine/set-dns`.
pub fn publish_acme_txt<S: Read + Write>(
    stream: &mut Ts2021NoiseStream<S>,
    host: &str,
    profile: &TailnetProfile,
    domain: &str,
    txt_value: &str,
) -> Result<(), String> {
    let req = SetDnsRequest {
        version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        name: format!("_acme-challenge.{}", domain.trim_end_matches('.')),
        value: txt_value.to_string(),
        record_type: "TXT".to_string(),
    };
    let _: serde_json::Value = noise_post_json(stream, host, "/machine/set-dns", &req)?;
    Ok(())
}

fn maybe_decompress_zstd(data: &[u8]) -> Result<Vec<u8>, String> {
    // Zstd magic number: 0xFD2FB528 little-endian -> [0x28, 0xB5, 0x2F, 0xFD].
    if data.len() >= 4 && data[..4] == [0x28, 0xB5, 0x2F, 0xFD] {
        let mut dec = ruzstd::decoding::StreamingDecoder::new(data)
            .map_err(|e| format!("zstd decoder init: {e}"))?;
        let mut out = Vec::new();
        dec.read_to_end(&mut out)
            .map_err(|e| format!("zstd decompress: {e}"))?;
        Ok(out)
    } else {
        Ok(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn netmap_applies_incremental_patches_and_whois_enforces_tagged_detection() {
        let k_owner = Keypair::generate().unwrap();
        let k_other = Keypair::generate().unwrap();
        let k_tagged = Keypair::generate().unwrap();
        let mut nm = NetmapState::default();

        nm.apply(MapResponse {
            domain: "tail1234.ts.net".into(),
            dns_config: Some(DnsConfig {
                cert_domains: vec!["macros-host.tail1234.ts.net".into()],
            }),
            user_profiles: vec![
                UserProfile {
                    id: 100,
                    login_name: "kyle@example.com".into(),
                    display_name: "Kyle".into(),
                },
                UserProfile {
                    id: 200,
                    login_name: "other@example.com".into(),
                    display_name: "Other".into(),
                },
                UserProfile {
                    id: 300,
                    login_name: "tagged-devices".into(),
                    display_name: "Tagged".into(),
                },
            ],
            peers: vec![
                WireNode {
                    id: 1,
                    user: 100,
                    name: "mbp.tail1234.ts.net.".into(),
                    key: format!("nodekey:{}", hex::encode(k_owner.public)),
                    addresses: vec!["100.64.0.10/32".into()],
                    ..Default::default()
                },
                WireNode {
                    id: 2,
                    user: 200,
                    name: "stranger.tail1234.ts.net.".into(),
                    key: format!("nodekey:{}", hex::encode(k_other.public)),
                    addresses: vec!["100.64.0.20/32".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        // Incremental patch adds a tagged peer and removes peer 2.
        nm.apply(MapResponse {
            peers_removed: vec![2],
            peers_changed: vec![WireNode {
                id: 3,
                user: 300,
                name: "ci-runner.tail1234.ts.net.".into(),
                key: format!("nodekey:{}", hex::encode(k_tagged.public)),
                addresses: vec!["100.64.0.30/32".into()],
                tags: vec!["tag:ci".into()],
                ..Default::default()
            }],
            ..Default::default()
        });

        let w1 = nm.whois_by_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10)), 12345);
        assert_eq!(w1.tailnet_user_id, Some(100));
        assert_eq!(w1.tailnet_user.as_deref(), Some("kyle@example.com"));
        assert!(!w1.is_tagged_device);

        // Removed peer 2 no longer resolves to a tailnet user.
        let w2 = nm.whois_by_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 20)), 12345);
        assert_eq!(w2.tailnet_user_id, None);

        // Tagged peer 3 is flagged `is_tagged_device = true` so `OwnerOnly` rejects it!
        let w3 = nm.whois_by_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 30)), 12345);
        assert!(w3.is_tagged_device);
        assert_eq!(w3.tailnet_tags, vec!["tag:ci"]);
    }
}
