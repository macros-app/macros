//! Persistent mux configuration (`config.json`), saved remote host bookmarks
//! (`hosts.json`), and `macros+pair://` pairing URI parsing/formatting.
//!
//! Files are written atomically (temp + rename, mode `0600` on Unix) under
//! `<state_dir>/mux/`. Explicit `(set-option "mux-..." ...)` calls in
//! `init.scm` override values loaded from `config.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{DEFAULT_EXCLUDE_PATTERNS, TerminalResizePolicy, mux_state_dir};

/// Transport backend selected by the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportMode {
    #[default]
    Tailnet,
    LocalHttps,
}

impl TransportMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "local-https" | "local_https" | "https" | "local" => Self::LocalHttps,
            _ => Self::Tailnet,
        }
    }
}

/// Auth policy mode persisted in `config.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthPolicyKind {
    #[default]
    OwnerOnly,
    TailnetAllowlist,
    Token,
}

impl AuthPolicyKind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "tailnet-allowlist" | "allowlist" => Self::TailnetAllowlist,
            "token" => Self::Token,
            _ => Self::OwnerOnly,
        }
    }
}

/// User-configured mux settings persisted to `<state_dir>/mux/config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedMuxConfig {
    pub enabled: bool,
    pub transport: TransportMode,
    pub hostname: String,
    pub control_url: String,
    pub ephemeral: bool,
    pub auth_policy: AuthPolicyKind,
    pub allowlist: Vec<String>,
    pub resize_policy: TerminalResizePolicy,
    pub local_https_port: u16,
    pub exclude_patterns: Vec<String>,
}

impl Default for SavedMuxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            transport: TransportMode::Tailnet,
            hostname: default_device_hostname(),
            control_url: "https://controlplane.tailscale.com".to_string(),
            ephemeral: false,
            auth_policy: AuthPolicyKind::OwnerOnly,
            allowlist: Vec::new(),
            resize_policy: TerminalResizePolicy::Active,
            local_https_port: 7820,
            exclude_patterns: DEFAULT_EXCLUDE_PATTERNS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

/// One saved remote host bookmark persisted to `<state_dir>/mux/hosts.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHost {
    /// Short alias used as the `host:name` buffer prefix (e.g. `workstation`).
    pub alias: String,
    /// Base HTTPS URL (e.g. `https://macros-workstation.tailnet.ts.net` or `https://192.168.1.5:7820`).
    pub url: String,
    /// Optional SHA-256 certificate fingerprint (required for self-signed `LocalHttps`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_fingerprint: Option<String>,
    /// Optional bearer token (for `LocalHttps` or token-authenticated hosts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHostsFile {
    #[serde(default)]
    pub hosts: Vec<SavedHost>,
}

/// Parsed components of a `macros+pair://` pairing URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairUri {
    /// Target host + optional `:port` (e.g. `macros-mbp.ts.net` or `127.0.0.1:7820`).
    pub authority: String,
    /// Single-use pairing code (e.g. `K7M4-Q9PX`).
    pub code: String,
    /// Optional SHA-256 cert fingerprint for self-signed `LocalHttps`.
    pub fingerprint: Option<String>,
}

impl PairUri {
    /// Corresponding HTTPS base URL (`https://<authority>`).
    pub fn base_url(&self) -> String {
        format!("https://{}", self.authority)
    }

    /// Derive a clean default short alias (e.g. `macros-mbp.tailnet.ts.net` -> `macros-mbp`).
    pub fn default_alias(&self) -> String {
        let host = self.authority.split(':').next().unwrap_or(&self.authority);
        let first = host.split('.').next().unwrap_or(host);
        if first.is_empty() {
            "remote".to_string()
        } else {
            first.to_string()
        }
    }
}

/// Format a `macros+pair://` URI for copying or encoding into a QR PNG.
pub fn format_pair_uri(authority: &str, code: &str, fingerprint: Option<&str>) -> String {
    match fingerprint {
        Some(fp) if !fp.is_empty() => {
            format!("macros+pair://{authority}?fp={fp}&code={code}")
        }
        _ => format!("macros+pair://{authority}?code={code}"),
    }
}

/// Parse a `macros+pair://<host[:port]>?code=<CODE>[&fp=<SHA256>]` URI.
pub fn parse_pair_uri(input: &str) -> Result<PairUri, String> {
    let trimmed = input.trim();
    let rest = trimmed
        .strip_prefix("macros+pair://")
        .ok_or("pairing URI must start with macros+pair://")?;
    let (authority, query) = rest
        .split_once('?')
        .ok_or("pairing URI is missing query parameters (?code=...)")?;
    let authority = authority.trim_end_matches('/');
    if authority.is_empty() || authority.contains('/') || authority.contains(char::is_whitespace) {
        return Err("invalid host authority in pairing URI".to_string());
    }
    let mut code = None;
    let mut fingerprint = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "code" if !v.is_empty() => code = Some(v.to_string()),
                "fp" if !v.is_empty() => fingerprint = Some(v.to_ascii_lowercase()),
                _ => {}
            }
        }
    }
    let code = code.ok_or("pairing URI is missing `code` parameter")?;
    Ok(PairUri {
        authority: authority.to_string(),
        code,
        fingerprint,
    })
}

pub fn config_path(base_dir: &Path) -> PathBuf {
    base_dir.join("config.json")
}

pub fn hosts_path(base_dir: &Path) -> PathBuf {
    base_dir.join("hosts.json")
}

pub fn load_config(base_dir: &Path) -> SavedMuxConfig {
    let path = config_path(base_dir);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(base_dir: &Path, cfg: &SavedMuxConfig) -> Result<(), String> {
    write_json_atomic(&config_path(base_dir), cfg)
}

pub fn load_hosts(base_dir: &Path) -> Vec<SavedHost> {
    let path = hosts_path(base_dir);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<SavedHostsFile>(&s).ok())
        .map(|f| f.hosts)
        .unwrap_or_default()
}

pub fn save_hosts(base_dir: &Path, hosts: &[SavedHost]) -> Result<(), String> {
    write_json_atomic(
        &hosts_path(base_dir),
        &SavedHostsFile {
            hosts: hosts.to_vec(),
        },
    )
}

/// Upsert a saved host by `alias` (or `url`) and persist to `<state_dir>/mux/hosts.json`.
pub fn upsert_host(base_dir: &Path, host: SavedHost) -> Result<Vec<SavedHost>, String> {
    let mut hosts = load_hosts(base_dir);
    if let Some(existing) = hosts
        .iter_mut()
        .find(|h| h.alias == host.alias || h.url == host.url)
    {
        *existing = host;
    } else {
        hosts.push(host);
    }
    save_hosts(base_dir, &hosts)?;
    Ok(hosts)
}

/// Remove a saved host by `alias` and persist.
pub fn remove_host(base_dir: &Path, alias: &str) -> Result<Vec<SavedHost>, String> {
    let mut hosts = load_hosts(base_dir);
    hosts.retain(|h| h.alias != alias);
    save_hosts(base_dir, &hosts)?;
    Ok(hosts)
}

pub fn default_config() -> SavedMuxConfig {
    load_config(&mux_state_dir())
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let body = serde_json::to_string_pretty(value).map_err(|e| format!("serialize json: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

fn default_device_hostname() -> String {
    let raw = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "host".to_string());
    let clean: String = raw
        .split('.')
        .next()
        .unwrap_or("host")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        "macros".to_string()
    } else if clean.starts_with("macros-") {
        clean
    } else {
        format!("macros-{clean}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_uri_round_trips_tailnet_and_local_https() {
        let u1 = format_pair_uri("macros-mbp.tailnet.ts.net", "K7M4-Q9PX", None);
        let p1 = parse_pair_uri(&u1).unwrap();
        assert_eq!(p1.authority, "macros-mbp.tailnet.ts.net");
        assert_eq!(p1.code, "K7M4-Q9PX");
        assert_eq!(p1.fingerprint, None);
        assert_eq!(p1.default_alias(), "macros-mbp");

        let fp = "a".repeat(64);
        let u2 = format_pair_uri("127.0.0.1:7820", "ABCD-2345", Some(&fp));
        let p2 = parse_pair_uri(&u2).unwrap();
        assert_eq!(p2.base_url(), "https://127.0.0.1:7820");
        assert_eq!(p2.fingerprint.as_deref(), Some(fp.as_str()));
        assert!(parse_pair_uri("https://example.com").is_err());
    }

    #[test]
    fn config_and_hosts_persist_atomically() {
        let dir = std::env::temp_dir().join(format!("macros-mux-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = SavedMuxConfig {
            hostname: "macros-test".into(),
            ephemeral: true,
            ..Default::default()
        };
        save_config(&dir, &cfg).unwrap();
        assert_eq!(load_config(&dir), cfg);

        let host = SavedHost {
            alias: "workstation".into(),
            url: "https://macros-workstation.ts.net".into(),
            cert_fingerprint: None,
            token: None,
        };
        let list = upsert_host(&dir, host.clone()).unwrap();
        assert_eq!(list, vec![host]);
        let list2 = remove_host(&dir, "workstation").unwrap();
        assert!(list2.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
