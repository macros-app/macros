//! Persistent multiplexer configuration (`config.json`), saved remote host bookmarks
//! (`hosts.json`), and `macros+pair://` pairing URI parsing/formatting.
//!
//! Files are written atomically (temp + rename, mode `0600` on Unix) under
//! `<state_dir>/multiplexer/`. Explicit `(set-option "multiplexer-..." ...)` calls in
//! `init.scm` override values loaded from `config.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{DEFAULT_EXCLUDE_PATTERNS, TerminalResizePolicy, multiplexer_state_dir};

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

/// User-configured multiplexer settings persisted to `<state_dir>/multiplexer/config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedMultiplexerConfig {
    pub enabled: bool,
    pub auto_start: bool,
    pub auto_reconnect: bool,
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

impl Default for SavedMultiplexerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: false,
            auto_reconnect: false,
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

impl SavedMultiplexerConfig {
    /// Apply one Scheme/Settings key-value config field update. Returns an
    /// error message for an invalid port or unknown key.
    pub fn apply_field(&mut self, key: &str, value: &str) -> Result<(), String> {
        let parse_csv = |s: &str| -> Vec<String> {
            s.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect()
        };
        match key {
            "transport" => self.transport = TransportMode::parse(value),
            "device-name" => self.hostname = value.to_string(),
            "auth-policy" => self.auth_policy = AuthPolicyKind::parse(value),
            "allowlist" => self.allowlist = parse_csv(value),
            "local-port" => {
                self.local_https_port = value
                    .parse::<u16>()
                    .map_err(|_| format!("multiplexer: invalid port '{value}'"))?;
            }
            "control-url" => self.control_url = value.to_string(),
            "ephemeral" => self.ephemeral = value == "true" || value == "1",
            "auto-start" => self.auto_start = value == "true" || value == "1",
            "auto-reconnect" => self.auto_reconnect = value == "true" || value == "1",
            "resize-policy" => self.resize_policy = TerminalResizePolicy::parse(value),
            "exclude-patterns" => self.exclude_patterns = parse_csv(value),
            _ => return Err(format!("multiplexer: unknown config key '{key}'")),
        }
        Ok(())
    }
}

/// One saved remote host bookmark persisted to `<state_dir>/multiplexer/hosts.json`.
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

pub use multiplexer_protocol::{PairUri, format_pair_uri, parse_pair_uri};

pub fn config_path(base_dir: &Path) -> PathBuf {
    base_dir.join("config.json")
}

pub fn hosts_path(base_dir: &Path) -> PathBuf {
    base_dir.join("hosts.json")
}

pub fn load_config(base_dir: &Path) -> SavedMultiplexerConfig {
    let path = config_path(base_dir);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(base_dir: &Path, cfg: &SavedMultiplexerConfig) -> Result<(), String> {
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

/// Upsert a saved host by `alias` (or `url`) and persist to `<state_dir>/multiplexer/hosts.json`.
pub fn upsert_host(base_dir: &Path, host: SavedHost) -> Result<Vec<SavedHost>, String> {
    let mut hosts = load_hosts(base_dir);
    hosts.retain(|h| h.alias != host.alias && h.url != host.url);
    hosts.push(host);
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

pub fn default_config() -> SavedMultiplexerConfig {
    load_config(&multiplexer_state_dir())
}

pub use super::write_json_atomic;

fn os_hostname() -> Option<String> {
    if let Ok(h) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME"))
        && !h.trim().is_empty()
    {
        return Some(h);
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is a valid writable buffer of `buf.len()` bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..end])
                && !s.trim().is_empty()
            {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

fn default_device_hostname() -> String {
    let raw = os_hostname().unwrap_or_else(|| "host".to_string());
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
        let dir =
            std::env::temp_dir().join(format!("macros-multiplexer-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = SavedMultiplexerConfig {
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
