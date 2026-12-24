//! Pure-Rust Tailscale TS2021 control-plane client, persistent node identity
//! profiles, incremental `NetmapState`, `WhoIs` peer identity resolver, and
//! `/machine/set-dns` ACME DNS-01 publisher.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use serde::{Deserialize, Deserializer, Serialize};

use crate::fs::write_json_atomic;
use crate::http::MAX_HTTP_BODY;
use crate::http::{MaybeTlsStream, connect_endpoint, http1_request, read_http_head_exact};
use crate::noise::{Keypair, Ts2021NoiseStream, bridge_noise_to_tokio};
use crate::types::{AuthMethod, PeerIdentity};

/// Tailscale control capability version advertised during TS2021 negotiation.
pub const TS2021_CAP_VER: u32 = 106;

/// Deserialize Go JSON `null` slices as `T::default()` (empty `Vec`).
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

// ── Persistent node profile (machine/node/disco keys + filelock) ────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredIdentity {
    machine_secret_hex: String,
    node_secret_hex: String,
    disco_secret_hex: String,
    hostname: String,
}

/// RAII lockfile guard preventing two processes from fighting over the
/// same persistent Tailscale device profile (`tailnet.lock`).
/// Uses kernel `flock(LOCK_EX | LOCK_NB)` on Unix (automatically released on
/// crash, immune to PID reuse / TOCTOU races).
#[derive(Debug)]
struct ProfileLock {
    #[cfg(any(unix, windows))]
    _file: std::fs::File,
    #[cfg(not(any(unix, windows)))]
    path: PathBuf,
}

impl ProfileLock {
    fn acquire(path: PathBuf) -> Result<Self, String> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|e| format!("open lock {}: {e}", path.display()))?;
            // SAFETY: `file.as_raw_fd()` is a valid open file descriptor owned by `file`.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                return Err(format!(
                    "Tailscale profile lock {} is held by another process (use a distinct hostname or ephemeral mode)",
                    path.display()
                ));
            }
            Ok(Self { _file: file })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) {
                        format!(
                            "Tailscale profile lock {} is held by another process (use a distinct hostname or ephemeral mode)",
                            path.display()
                        )
                    } else {
                        format!("lock {}: {e}", path.display())
                    }
                })?;
            let _ = file.write_all(format!("{}\n", std::process::id()).as_bytes());
            Ok(Self { _file: file })
        }
        #[cfg(not(any(unix, windows)))]
        {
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
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                    "Tailscale profile lock {} is held by another process (use a distinct hostname or ephemeral mode)",
                    path.display()
                )),
                Err(e) => Err(format!("lock {}: {e}", path.display())),
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Persistent (or ephemeral) cryptographic identity for one Tailscale device.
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
    /// Load or create a persistent profile under `<state_dir>/profiles/<name>/`,
    /// acquiring an exclusive lockfile to prevent two processes from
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
            machine_secret_hex: crate::hex::encode(machine_key.secret),
            node_secret_hex: crate::hex::encode(node_key.secret),
            disco_secret_hex: crate::hex::encode(disco_key.secret),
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
        format!("nodekey:{}", crate::hex::encode(self.node_key.public))
    }

    pub fn disco_key_str(&self) -> String {
        format!("discokey:{}", crate::hex::encode(self.disco_key.public))
    }

    pub fn certs_dir(&self) -> PathBuf {
        self.profile_dir.join("certs")
    }

    pub fn hostinfo(&self, preferred_derp: u16) -> Hostinfo {
        Hostinfo {
            hostname: self.hostname.clone(),
            os: std::env::consts::OS.to_string(),
            backend_log_id: format!("tailnet-{}", self.hostname),
            request_tags: Vec::new(),
            net_info: (preferred_derp > 0).then_some(NetInfo { preferred_derp }),
        }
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
        "tailnet".to_string()
    } else {
        clean
    }
}

pub fn decode_key32(hex_or_prefixed: &str) -> Result<[u8; 32], String> {
    let stripped = hex_or_prefixed
        .split_once(':')
        .map_or(hex_or_prefixed, |(_, rest)| rest);
    let bytes = crate::hex::decode(stripped).map_err(|e| format!("invalid hex key: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!("expected 32-byte key, got {}", bytes.len()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

// ── Tailscale Control JSON Wire Structures ──────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlKeyResponse {
    #[serde(default, alias = "PublicKey")]
    pub public_key: String,
    #[serde(default, alias = "LegacyPublicKey")]
    pub legacy_public_key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct NetInfo {
    #[serde(rename = "PreferredDERP", default)]
    pub preferred_derp: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Hostinfo {
    pub hostname: String,
    #[serde(rename = "OS")]
    pub os: String,
    #[serde(rename = "BackendLogID")]
    pub backend_log_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub request_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_info: Option<NetInfo>,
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
    #[serde(rename = "AuthURL", alias = "AuthUrl", default)]
    pub auth_url: String,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MapRequest {
    #[serde(rename = "Version")]
    pub capability_version: u32,
    pub node_key: String,
    pub disco_key: String,
    #[serde(default)]
    pub endpoints: Vec<String>,
    pub stream: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omit_peers: bool,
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
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub login_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub display_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WireNode {
    #[serde(rename = "ID", default)]
    pub id: u64,
    #[serde(default)]
    pub user: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub disco_key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub addresses: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub endpoints: Vec<String>,
    #[serde(
        rename = "DERP",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub derp: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub key_expiry: Option<String>,
}

/// Incremental per-peer patch sent in `MapResponse.PeersChangedPatch` (capver >= 28).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PeerChange {
    #[serde(rename = "NodeID", default)]
    pub node_id: u64,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub endpoints: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpNode {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(rename = "RegionID", default)]
    pub region_id: u16,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub host_name: String,
    #[serde(
        rename = "IPv4",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub ipv4: String,
    #[serde(rename = "DERPPort", default)]
    pub derp_port: u16,
    #[serde(rename = "STUNOnly", default)]
    pub stun_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpRegion {
    #[serde(rename = "RegionID", default)]
    pub region_id: u16,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub region_code: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub region_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub nodes: Vec<DerpNode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DerpMap {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub regions: HashMap<String, DerpRegion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DnsConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cert_domains: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MapResponse {
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default)]
    pub node: Option<WireNode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub peers: Vec<WireNode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub peers_changed: Vec<WireNode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub peers_changed_patch: Vec<PeerChange>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub peers_removed: Vec<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub user_profiles: Vec<UserProfile>,
    #[serde(rename = "DERPMap", default)]
    pub derp_map: Option<DerpMap>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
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
        if let Some(dm) = resp.derp_map
            && !dm.regions.is_empty()
        {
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
        if !resp.peers_changed.is_empty()
            || !resp.peers_removed.is_empty()
            || !resp.peers_changed_patch.is_empty()
        {
            for id in resp.peers_removed {
                self.peers.remove(&id);
            }
            for p in &resp.peers_changed {
                if let Some(parsed) = ParsedNode::from_wire(p) {
                    self.peers.insert(parsed.id, parsed);
                }
            }
            for patch in resp.peers_changed_patch {
                if let Some(peer) = self.peers.get_mut(&patch.node_id) {
                    if let Some(k) = patch.key.as_deref()
                        && let Ok(key) = decode_key32(k)
                    {
                        peer.key = key;
                    }
                    if let Some(eps) = patch.endpoints {
                        peer.endpoints = eps;
                    }
                }
            }
            self.rebuild_indexes();
        }
    }

    fn resolve_user(&self, node: &ParsedNode) -> (Option<String>, bool) {
        let login = self
            .user_profiles
            .get(&node.user_id)
            .map(|u| u.login_name.clone())
            .filter(|s| !s.is_empty());
        let is_tagged = node.is_tagged
            || login
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("tagged-devices"));
        (login, is_tagged)
    }

    /// Returns `true` if `src_ip` is an AllowedIP belonging to the peer identified by `peer_key`.
    pub fn peer_owns_ip(&self, peer_key: &[u8; 32], src_ip: IpAddr) -> bool {
        self.peer_by_key
            .get(peer_key)
            .and_then(|id| self.peers.get(id))
            .is_some_and(|p| p.addresses.contains(&src_ip))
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
        let (login, is_tagged) = self.resolve_user(peer);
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
        let (login, tagged) = self.resolve_user(me);
        (Some(me.user_id), login, tagged)
    }
}

/// Fetch the Tailscale control server's Curve25519 Noise public key via `GET /key?v=<capver>`.
pub fn fetch_control_public_key(
    control_url: &str,
    pinned_fingerprint: Option<&str>,
) -> Result<[u8; 32], String> {
    let path = format!("/key?v={TS2021_CAP_VER}");
    let resp = http1_request(
        control_url,
        "GET",
        Some(&path),
        &[],
        &[],
        pinned_fingerprint,
        Duration::from_secs(15),
        MAX_HTTP_BODY,
    )?;
    if resp.status != 200 {
        return Err(format!("GET /key failed: HTTP {}", resp.status));
    }
    let parsed: ControlKeyResponse =
        serde_json::from_slice(&resp.body).map_err(|e| format!("parse /key JSON: {e}"))?;
    let raw_key = if !parsed.public_key.is_empty() {
        parsed.public_key
    } else {
        parsed.legacy_public_key
    };
    decode_key32(&raw_key)
}

/// Multiplexed HTTP/2 (`h2c`) client running inside an authenticated TS2021
/// Noise_IK control tunnel (`controlplane.tailscale.com` / Headscale compatible).
#[derive(Clone)]
pub struct Ts2021H2Client {
    rt: Arc<tokio::runtime::Runtime>,
    send_req: h2::client::SendRequest<Bytes>,
    shutdown: Arc<AtomicBool>,
}

impl Ts2021H2Client {
    /// Open a TS2021 Noise_IK encrypted stream via `POST /ts2021` with the
    /// exact 101-byte `X-Tailscale-Handshake` header, then negotiate HTTP/2 (`h2`)
    /// inside the Noise tunnel!
    pub fn connect(
        control_url: &str,
        machine_key: Keypair,
        server_public_key: [u8; 32],
        pinned_fingerprint: Option<&str>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let (mut stream, ep) =
            connect_endpoint(control_url, pinned_fingerprint, Duration::from_secs(30))?;
        let host = ep.host_header();
        let base_path = ep.base_path;

        let (init_101, pending) = Ts2021NoiseStream::<MaybeTlsStream>::start_deferred(
            machine_key,
            server_public_key,
            TS2021_CAP_VER as u16,
        )?;
        let handshake_b64 = B64.encode(&init_101);
        let req = format!(
            "POST {base_path}/ts2021 HTTP/1.1\r\n\
             Host: {host}\r\n\
             Upgrade: tailscale-control-protocol\r\n\
             Connection: upgrade\r\n\
             X-Tailscale-Handshake: {handshake_b64}\r\n\
             Content-Length: 0\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| format!("write /ts2021 upgrade: {e}"))?;

        let head = read_http_head_exact(&mut stream, 16 * 1024)?;
        if !head.starts_with("HTTP/1.1 101") {
            let first = head.lines().next().unwrap_or("");
            return Err(format!("TS2021 upgrade rejected: {first}"));
        }

        let noise = pending.finish(stream)?;
        noise
            .inner_ref()
            .set_read_timeout(Some(Duration::from_millis(5)));

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .thread_name("tailnet-ts2021-h2")
                .build()
                .map_err(|e| format!("build ts2021 tokio runtime: {e}"))?,
        );
        let io = bridge_noise_to_tokio(noise, rt.handle(), shutdown.clone());
        let send_req = rt.block_on(async move {
            let (send_req, conn) = h2::client::handshake(io)
                .await
                .map_err(|e| format!("TS2021 HTTP/2 handshake failed: {e}"))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok::<_, String>(send_req)
        })?;

        Ok(Self {
            rt,
            send_req,
            shutdown,
        })
    }

    /// Perform one unary JSON `POST https://unused<path>` over HTTP/2 inside Noise.
    pub fn post_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        payload: &Req,
    ) -> Result<Resp, String> {
        let body = serde_json::to_vec(payload).map_err(|e| format!("serialize {path}: {e}"))?;
        let send_req = self.send_req.clone();
        let path_owned = path.to_string();
        let resp_bytes = self.rt.block_on(async move {
            let mut ready = send_req
                .ready()
                .await
                .map_err(|e| format!("H2 ready for {path_owned}: {e}"))?;
            let req = http::Request::builder()
                .method(http::Method::POST)
                .uri(format!("https://unused{path_owned}"))
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(())
                .map_err(|e| format!("H2 request build: {e}"))?;
            let (resp_fut, mut send_stream) = ready
                .send_request(req, body.is_empty())
                .map_err(|e| format!("H2 send_request {path_owned}: {e}"))?;
            if !body.is_empty() {
                send_stream
                    .send_data(Bytes::from(body), true)
                    .map_err(|e| format!("H2 send_data {path_owned}: {e}"))?;
            }
            let resp = resp_fut
                .await
                .map_err(|e| format!("H2 response {path_owned}: {e}"))?;
            let status = resp.status();
            let mut recv = resp.into_body();
            let mut acc = Vec::new();
            while let Some(chunk) = recv.data().await {
                let bytes = chunk.map_err(|e| format!("H2 read body {path_owned}: {e}"))?;
                let _ = recv.flow_control().release_capacity(bytes.len());
                if acc.len().saturating_add(bytes.len()) > MAX_HTTP_BODY {
                    return Err(format!(
                        "H2 response {path_owned} exceeded {} byte cap",
                        MAX_HTTP_BODY
                    ));
                }
                acc.extend_from_slice(&bytes);
            }
            if !status.is_success() {
                return Err(format!(
                    "H2 POST {path_owned} failed (HTTP {}): {}",
                    status.as_u16(),
                    String::from_utf8_lossy(&acc)
                ));
            }
            Ok::<_, String>(acc)
        })?;
        serde_json::from_slice(&resp_bytes).map_err(|e| format!("parse {path} response: {e}"))
    }

    /// Open a streaming HTTP/2 `POST https://unused/machine/map` and apply each
    /// 4-byte LE length-prefixed JSON/zstd `MapResponse` frame into `netmap`.
    pub fn stream_map(
        &self,
        req_payload: &MapRequest,
        netmap: &Arc<RwLock<NetmapState>>,
        max_frames: Option<usize>,
    ) -> Result<(), String> {
        let body =
            serde_json::to_vec(req_payload).map_err(|e| format!("serialize /machine/map: {e}"))?;
        let send_req = self.send_req.clone();
        let nm = netmap.clone();
        let shutdown = self.shutdown.clone();

        self.rt.block_on(async move {
            let mut ready = send_req
                .ready()
                .await
                .map_err(|e| format!("H2 ready for /machine/map: {e}"))?;
            let req = http::Request::builder()
                .method(http::Method::POST)
                .uri("https://unused/machine/map")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(())
                .map_err(|e| format!("H2 /machine/map build: {e}"))?;
            let (resp_fut, mut send_stream) = ready
                .send_request(req, false)
                .map_err(|e| format!("H2 /machine/map send: {e}"))?;
            send_stream
                .send_data(Bytes::from(body), true)
                .map_err(|e| format!("H2 /machine/map body: {e}"))?;

            let resp = resp_fut
                .await
                .map_err(|e| format!("H2 /machine/map response: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "H2 POST /machine/map failed (HTTP {})",
                    resp.status().as_u16()
                ));
            }
            let mut recv = resp.into_body();
            let mut buf = Vec::new();
            let mut count = 0usize;
            let mut last_activity = std::time::Instant::now();
            const MAP_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
            loop {
                if shutdown.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if max_frames.is_none() && last_activity.elapsed() > MAP_IDLE_TIMEOUT {
                    return Err("H2 /machine/map idle timeout (no keepalive for 180s)".into());
                }
                let next = tokio::time::timeout(Duration::from_millis(200), recv.data()).await;
                let chunk = match next {
                    Err(_) => continue,
                    Ok(None) => {
                        if max_frames.is_none() {
                            return Err("H2 /machine/map stream closed by server".into());
                        }
                        break;
                    }
                    Ok(Some(c)) => c,
                };
                last_activity = std::time::Instant::now();
                let bytes = chunk.map_err(|e| format!("H2 /machine/map read: {e}"))?;
                let _ = recv.flow_control().release_capacity(bytes.len());
                buf.extend_from_slice(&bytes);

                while buf.len() >= 4 {
                    let frame_len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                    if frame_len == 0 || frame_len > 32 * 1024 * 1024 {
                        return Err(format!("invalid map frame length: {frame_len}"));
                    }
                    if buf.len() < 4 + frame_len {
                        break;
                    }
                    let payload = buf[4..4 + frame_len].to_vec();
                    buf.drain(..4 + frame_len);
                    let json_bytes = maybe_decompress_zstd(&payload)?;
                    let msg: MapResponse = serde_json::from_slice(&json_bytes)
                        .map_err(|e| format!("parse MapResponse: {e}"))?;
                    nm.write().unwrap().apply(msg);
                    count += 1;
                    if let Some(limit) = max_frames
                        && count >= limit
                    {
                        return Ok(());
                    }
                }
            }
            Ok(())
        })
    }
}

/// Perform device registration via HTTP/2 `POST /machine/register`, looping
/// followup long-polls until Tailscale authorizes the device or `stop` is set.
pub fn register_device<F>(
    client: &Ts2021H2Client,
    profile: &TailnetProfile,
    auth_key: Option<&str>,
    stop: &AtomicBool,
    mut on_auth_url: F,
) -> Result<RegisterResponse, String>
where
    F: FnMut(&str),
{
    let req = RegisterRequest {
        version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        auth: auth_key.filter(|k| !k.is_empty()).map(|k| RegisterAuth {
            auth_key: Some(k.to_string()),
        }),
        hostinfo: profile.hostinfo(0),
        ephemeral: profile.ephemeral,
        followup: None,
    };

    let mut resp: RegisterResponse = client.post_json("/machine/register", &req)?;
    if !resp.error.is_empty() {
        return Err(format!("control register error: {}", resp.error));
    }
    let mut last_auth_url = String::new();
    // Tailscale considers registration complete once `AuthURL` is empty (and
    // no error / expired key was reported); `MachineAuthorized` may still be
    // false on tailnets with admin device approval or on the followup reply.
    while !resp.machine_authorized && !resp.auth_url.is_empty() {
        if stop.load(Ordering::Relaxed) {
            return Err("Tailscale registration cancelled".into());
        }
        if resp.node_key_expired {
            return Err("node key expired — re-authentication required".into());
        }
        if resp.auth_url != last_auth_url {
            last_auth_url = resp.auth_url.clone();
            on_auth_url(&last_auth_url);
        }
        let mut follow = req.clone();
        follow.auth = None;
        follow.followup = Some(last_auth_url.clone());
        match client.post_json::<_, RegisterResponse>("/machine/register", &follow) {
            Ok(next) => {
                if !next.error.is_empty() {
                    return Err(format!("control register followup error: {}", next.error));
                }
                resp = next;
            }
            Err(e) if e.contains("HTTP 410") || e.contains("auth path not found") => {
                // Tailscale deletes the ephemeral auth path as soon as the user
                // clicks Connect in the browser (or when the URL expires).
                // Re-query `/machine/register` without `Followup`: if approved,
                // Tailscale immediately returns `AuthURL == ""` / `MachineAuthorized == true`.
                let mut check = req.clone();
                check.auth = None;
                check.followup = None;
                let next: RegisterResponse = client.post_json("/machine/register", &check)?;
                if !next.error.is_empty() {
                    return Err(format!("control register error: {}", next.error));
                }
                resp = next;
            }
            Err(e) => return Err(e),
        }
    }
    if resp.node_key_expired {
        return Err("node key expired — re-authentication required".into());
    }
    Ok(resp)
}

/// Publish our `Hostinfo` (including `NetInfo.PreferredDERP`) via a non-streaming
/// `POST /machine/map` (`Stream: false, OmitPeers: true`). Tailscale's control
/// plane treats streaming `/machine/map` requests with `Version >= 68` as
/// read-only and ignores `Hostinfo` on them.
pub fn publish_preferred_derp(
    client: &Ts2021H2Client,
    profile: &TailnetProfile,
    netmap: &Arc<RwLock<NetmapState>>,
    preferred_derp: u16,
) -> Result<(), String> {
    let req = MapRequest {
        capability_version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        disco_key: profile.disco_key_str(),
        endpoints: Vec::new(),
        stream: false,
        omit_peers: true,
        hostinfo: profile.hostinfo(preferred_derp),
        compress: "zstd".to_string(),
        keep_alive: false,
    };
    client.stream_map(&req, netmap, Some(1))
}

/// Stream length-prefixed `MapResponse` frames from HTTP/2 `POST /machine/map`,
/// supporting both plain JSON and `zstd`-compressed frames (`ruzstd`).
pub fn fetch_and_apply_map_stream(
    client: &Ts2021H2Client,
    profile: &TailnetProfile,
    netmap: &Arc<RwLock<NetmapState>>,
    preferred_derp: u16,
    max_frames: Option<usize>,
) -> Result<(), String> {
    let req = MapRequest {
        capability_version: TS2021_CAP_VER,
        node_key: profile.node_key_str(),
        disco_key: profile.disco_key_str(),
        endpoints: Vec::new(),
        stream: true,
        omit_peers: false,
        hostinfo: profile.hostinfo(preferred_derp),
        compress: "zstd".to_string(),
        keep_alive: true,
    };
    client.stream_map(&req, netmap, max_frames)
}

/// Publish an ACME DNS-01 `_acme-challenge.<domain>` TXT record via HTTP/2 `POST /machine/set-dns`.
pub fn publish_acme_txt(
    client: &Ts2021H2Client,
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
    let _: serde_json::Value = client.post_json("/machine/set-dns", &req)?;
    Ok(())
}

fn maybe_decompress_zstd(data: &[u8]) -> Result<Vec<u8>, String> {
    const MAX_DECOMPRESSED_MAP_BYTES: u64 = 32 * 1024 * 1024;
    // Zstd magic number: 0xFD2FB528 little-endian -> [0x28, 0xB5, 0x2F, 0xFD].
    if data.len() >= 4 && data[..4] == [0x28, 0xB5, 0x2F, 0xFD] {
        let dec = ruzstd::decoding::StreamingDecoder::new(data)
            .map_err(|e| format!("zstd decoder init: {e}"))?;
        let mut out = Vec::new();
        dec.take(MAX_DECOMPRESSED_MAP_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("zstd decompress: {e}"))?;
        if out.len() as u64 > MAX_DECOMPRESSED_MAP_BYTES {
            return Err("zstd map frame exceeded 32 MiB decompressed cap".into());
        }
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
                    key: format!("nodekey:{}", crate::hex::encode(k_owner.public)),
                    addresses: vec!["100.64.0.10/32".into()],
                    ..Default::default()
                },
                WireNode {
                    id: 2,
                    user: 200,
                    name: "stranger.tail1234.ts.net.".into(),
                    key: format!("nodekey:{}", crate::hex::encode(k_other.public)),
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
                key: format!("nodekey:{}", crate::hex::encode(k_tagged.public)),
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

    #[test]
    #[ignore]
    fn live_controlplane_probe() {
        let server_pub =
            fetch_control_public_key("https://controlplane.tailscale.com", None).unwrap();
        let machine_key = Keypair::generate().unwrap();
        let node_key = Keypair::generate().unwrap();

        let client = Ts2021H2Client::connect(
            "https://controlplane.tailscale.com",
            machine_key,
            server_pub,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let reg_req = RegisterRequest {
            version: TS2021_CAP_VER,
            node_key: format!("nodekey:{}", crate::hex::encode(node_key.public)),
            auth: None,
            followup: None,
            hostinfo: Hostinfo {
                hostname: "tailnet-probe".into(),
                os: std::env::consts::OS.into(),
                backend_log_id: "tailnet-probe".into(),
                request_tags: Vec::new(),
                net_info: None,
            },
            ephemeral: true,
        };
        let res = client
            .post_json::<_, RegisterResponse>("/machine/register", &reg_req)
            .expect("live /machine/register succeeded");
        eprintln!("LIVE REGISTER RESPONSE: {res:?}");
        assert!(
            res.auth_url.starts_with("https://login.tailscale.com/"),
            "expected real Tailscale AuthURL, got: {res:?}"
        );
    }
}
