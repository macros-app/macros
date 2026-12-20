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
pub mod ot;
pub mod protocol;
pub mod qr;
pub mod server;
pub mod transport;

pub use byte_ot::{ClientId, HOST_CLIENT_ID};
pub use tailnet::fs::{
    constant_time_eq, random_hex, write_bytes_atomic_private, write_json_atomic,
};
pub use tailnet::http::{self, MAX_HTTP_BODY, MAX_HTTP_HEAD};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Minimum wire protocol version accepted by this build.
pub const PROTOCOL_MIN_VERSION: u32 = 1;

/// Maximum single text/hex edit payload accepted from a client (16 MiB).
pub const MAX_EDIT_BYTES: usize = 16 << 20;
/// Maximum simultaneous connected clients on one mux host.
pub const MAX_CLIENTS: usize = 32;
/// Bounded per-client outbound WebSocket message queue capacity.
pub const CLIENT_QUEUE_CAP: usize = 256;
/// Maximum inflight unacknowledged operations tracked per client.
pub const MAX_INFLIGHT_OPS: usize = 64;

/// Stable monotonic identifier for a buffer within a single host session.
/// Never reused even if a buffer is renamed or killed.
pub type BufferId = u64;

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
    if let Some(dir) = dirs::cache_dir() {
        return dir.join("macros").join("mux");
    }
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` is a trivial, always-safe POSIX syscall.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir()
            .join(format!("macros-{uid}"))
            .join("mux")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("macros").join("mux")
    }
}

/// Default sensitive-buffer exclusion globs (hidden from mux unless explicitly
/// shared via `mux-share-buffer`).
pub const DEFAULT_EXCLUDE_PATTERNS: &[&str] = &[
    "*authinfo*",
    "*secret*",
    "*token*",
    "*credential*",
    "mcp-token",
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
        .map(|p| p.trim_end_matches(['/', '\\']))
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .filter(|b| !b.is_empty())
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
