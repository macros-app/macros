//! Macros Buffer Multiplexer (`mux`): Rex-style HTTPS + WebSocket buffer
//! multiplexing over local HTTPS or a pure-Rust Tailscale device node.
//!
//! Architecture overview (see `docs/plans/buffer-mux.md`):
//! - [`protocol`]: Versioned JSON + binary WebSocket messages for all 5 buffer
//!   kinds (Text, Special, Terminal, Grid, Hex), LSP, path completion, search,
//!   remote prompts, and one-time pairing exchange.
//! - [`ot`]: 1D byte-range operational transformation, cursor shifting,
//!   bounded revision ring buffer, and origin-tagged selective undo.
//! - [`transport`]: Pluggable [`transport::MuxTransport`] trait with
//!   [`transport::local_https::LocalHttpsTransport`] (Phase 1) and pure-Rust
//!   Tailscale userspace transport (Phase 4).
//! - [`server`]: HTTPS router + `tungstenite` WebSocket hub with bounded
//!   per-client backpressure queues and short-lived pairing codes.
//! - [`config`]: Atomic `config.json` / `hosts.json` persistence and
//!   `macros+pair://` URI codec.
//! - [`qr`]: Pure-Rust QR code → crisp PNG rasterizer for `*mux*` pairing UI.

// Phase 1 lays down the complete mux protocol, OT engine, config/QR helpers,
// and HTTPS/WS server before Phases 2–4 wire them into Editor and Tailnet.
#![allow(dead_code)]

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub mod cli;
pub mod client;
pub mod config;
pub mod daemon;
pub mod http;
pub mod ot;
pub mod protocol;
pub mod qr;
pub mod server;
pub mod transport;

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Minimum wire protocol version accepted by this build.
pub const PROTOCOL_MIN_VERSION: u32 = 1;

/// Maximum single text/hex edit payload accepted from a client (16 MiB).
pub const MAX_EDIT_BYTES: usize = 16 << 20;
/// Maximum HTTP request body accepted by the mux router (16 MiB).
pub const MAX_HTTP_BODY: usize = 16 << 20;
/// Maximum HTTP header block size (64 KiB).
pub const MAX_HTTP_HEAD: u64 = 64 << 10;
/// Maximum simultaneous connected clients on one mux host.
pub const MAX_CLIENTS: usize = 32;
/// Bounded per-client outbound WebSocket message queue capacity.
pub const CLIENT_QUEUE_CAP: usize = 256;
/// Maximum inflight unacknowledged operations tracked per client.
pub const MAX_INFLIGHT_OPS: usize = 64;

/// Stable monotonic identifier for a buffer within a single host session.
/// Never reused even if a buffer is renamed or killed.
pub type BufferId = u64;

/// Stable identifier for a connected client (`0` is reserved for the host).
pub type ClientId = u64;

/// Client ID reserved for edits originating on the host itself.
pub const HOST_CLIENT_ID: ClientId = 0;

/// The five first-class buffer kinds supported by the multiplexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferKind {
    Text,
    Special,
    Terminal,
    Grid,
    Hex,
}

impl BufferKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Special => "special",
            Self::Terminal => "term",
            Self::Grid => "grid",
            Self::Hex => "hex",
        }
    }
}

/// Access level granted to an authenticated peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessLevel {
    ReadOnly,
    ReadWrite,
    Owner,
}

/// Capabilities granted to an authenticated peer on `Welcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPermissions {
    pub level: AccessLevel,
    pub can_edit: bool,
    pub can_save: bool,
    pub can_eval_commands: bool,
    pub can_open_files: bool,
}

impl PeerPermissions {
    pub fn for_level(level: AccessLevel) -> Self {
        match level {
            AccessLevel::ReadOnly => Self {
                level,
                can_edit: false,
                can_save: false,
                can_eval_commands: false,
                can_open_files: false,
            },
            AccessLevel::ReadWrite => Self {
                level,
                can_edit: true,
                can_save: true,
                can_eval_commands: false,
                can_open_files: true,
            },
            AccessLevel::Owner => Self {
                level,
                can_edit: true,
                can_save: true,
                can_eval_commands: true,
                can_open_files: true,
            },
        }
    }
}

/// Resize policy for multiplexed terminal buffers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalResizePolicy {
    /// Rex-style: the most recently focused/typing client sets the PTY size.
    #[default]
    Active,
    /// tmux-style: minimum cols × minimum rows across all attached clients.
    Smallest,
    /// Host GUI controls PTY dimensions; remote clients scroll/clip.
    Host,
}

impl TerminalResizePolicy {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "smallest" => Self::Smallest,
            "host" => Self::Host,
            _ => Self::Active,
        }
    }
}

/// Constant-time byte comparison for bearer tokens and pairing codes.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Generate `n_bytes` of OS CSPRNG randomness encoded as lowercase hex.
pub fn random_hex(n_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; n_bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("OS CSPRNG error: {e}"))?;
    Ok(hex::encode(buf))
}

/// Generate a human-readable 8-character single-use pairing code (`XXXX-XXXX`),
/// omitting ambiguous glyphs (`0/O`, `1/I/L`).
pub fn random_pair_code() -> Result<String, String> {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| format!("OS CSPRNG error: {e}"))?;
    let mut out = String::with_capacity(9);
    for (i, b) in raw.into_iter().enumerate() {
        if i == 4 {
            out.push('-');
        }
        out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
    }
    Ok(out)
}

/// Default per-user state directory for mux profiles, certs, config, and hosts.
pub fn mux_state_dir() -> PathBuf {
    crate::runtime::persistence_directory().join("mux")
}

/// Default per-user cache directory for transient mux files (such as QR PNGs).
pub fn mux_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("macros")
        .join("mux")
}

/// Atomically write sensitive bytes (`hosts.json`, `config.json`, ACME keys,
/// pairing QR PNGs) to `path` with mode `0600` created from the very first open
/// (zero `0644 -> 0600` TOCTOU window) and a randomized temp filename in `path`'s
/// directory (ensuring parent dir is `0700` on Unix).
pub fn write_bytes_atomic_private(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let suffix = random_hex(8).unwrap_or_else(|_| format!("{}", std::process::id()));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("mux");
    let tmp = path.with_file_name(format!(".{file_name}.{suffix}.tmp"));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("create {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename {}: {e}", path.display()));
    }
    Ok(())
}

/// Default sensitive-buffer exclusion globs (hidden from mux unless explicitly
/// shared via `mux-share-buffer`).
pub const DEFAULT_EXCLUDE_PATTERNS: &[&str] = &[
    "*authinfo*",
    "*secrets*",
    "*gpg*",
    "*.gpg",
    ".env*",
    "*.env",
    "*.env.*",
    "*.pem",
    "*.key",
    "id_rsa*",
    "id_ed25519*",
    "*mcp-server*",
    "*mux*",
];

/// Simple glob match supporting `*` wildcards (case-insensitive on ASCII).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<u8> = pattern.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let t: Vec<u8> = text.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Returns `true` if a buffer name or path matches any sensitive exclusion pattern.
pub fn is_excluded_buffer(name: &str, path: Option<&str>, patterns: &[String]) -> bool {
    let basename = path
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .unwrap_or(name);
    patterns
        .iter()
        .any(|pat| glob_matches(pat, name) || glob_matches(pat, basename))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_and_pair_code_basics() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"short", b"longer"));
        let code = random_pair_code().unwrap();
        assert_eq!(code.len(), 9);
        assert_eq!(code.as_bytes()[4], b'-');
    }

    #[test]
    fn sensitive_buffer_exclusions_match_names_and_paths() {
        let pats: Vec<String> = DEFAULT_EXCLUDE_PATTERNS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert!(is_excluded_buffer("*authinfo*", None, &pats));
        assert!(is_excluded_buffer(
            "authinfo.gpg",
            Some("/home/u/.authinfo.gpg"),
            &pats
        ));
        assert!(is_excluded_buffer(".env", Some("/proj/.env"), &pats));
        assert!(is_excluded_buffer(
            ".env.local",
            Some("/proj/.env.local"),
            &pats
        ));
        assert!(is_excluded_buffer("server.key", None, &pats));
        assert!(is_excluded_buffer("*mux*", None, &pats));
        assert!(!is_excluded_buffer(
            "main.rs",
            Some("/proj/src/main.rs"),
            &pats
        ));
    }
}
