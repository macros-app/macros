//! Macros Buffer Multiplexer: Rex-style HTTPS + WebSocket buffer
//! multiplexing over local HTTPS or a pure-Rust Tailscale device node.
//!
//! Architecture overview (see `docs/plans/buffer-multiplexer.md`):
//! - [`protocol`]: Versioned JSON + binary WebSocket messages for all 5 buffer
//!   kinds (Text, Special, Terminal, Grid, Hex), LSP, path completion, search,
//!   remote prompts, and one-time pairing exchange.
//! - [`ot`]: 1D byte-range operational transformation, cursor shifting,
//!   bounded revision ring buffer, and origin-tagged selective undo.
//! - [`transport`]: Pluggable [`transport::MultiplexerTransport`] trait with
//!   [`transport::local_https::LocalHttpsTransport`] (Phase 1) and pure-Rust
//!   Tailscale userspace transport (Phase 4).
//! - [`server`]: HTTPS router + RFC 6455 WebSocket hub with bounded
//!   per-client backpressure queues and short-lived pairing codes.
//! - [`config`]: Atomic `config.json` / `hosts.json` persistence and
//!   `macros+pair://` URI codec.
//! - [`qr`]: Pure-Rust QR code → crisp PNG rasterizer for `*multiplexer*` pairing UI.

// Phase 1 lays down the complete multiplexer protocol, OT engine, config/QR helpers,
// and HTTPS/WS server before Phases 2–4 wire them into Editor and Tailnet.
#![allow(dead_code)]

use std::path::PathBuf;

pub mod cli;
pub mod client;
pub mod config;
pub mod daemon;
pub mod grid_wire;
pub mod ot;
pub mod prose_wire;
pub mod protocol;
pub mod qr;
mod qr_encode;
pub mod server;
pub mod term_wire;
pub mod tokens;
pub mod transport;

pub use multiplexer_protocol::{
    AccessLevel, BufferId, BufferKind, ClientId, HOST_CLIENT_ID, MAX_EDIT_BYTES, MAX_UPLOAD_BYTES,
    PROTOCOL_MIN_VERSION, PROTOCOL_VERSION, PeerPermissions, TerminalResizePolicy,
};
pub use tailnet::fs::{
    constant_time_eq, random_hex, write_bytes_atomic_private, write_json_atomic,
};
pub use tailnet::http::{self, MAX_HTTP_BODY, MAX_HTTP_HEAD};

/// Maximum simultaneous connected clients on one multiplexer host.
pub const MAX_CLIENTS: usize = 32;
/// Bounded per-client outbound WebSocket message queue capacity.
pub const CLIENT_QUEUE_CAP: usize = 256;
/// Maximum inflight unacknowledged operations tracked per client.
pub const MAX_INFLIGHT_OPS: usize = 64;
/// Automatic full-buffer syntax highlight streaming cap (256 KiB); larger files
/// stream `[0, AUTO_HIGHLIGHT_MAX_BYTES)` automatically and serve deeper ranges
/// on demand via `ClientMsg::RequestHighlights`.
pub const AUTO_HIGHLIGHT_MAX_BYTES: usize = 256 * 1024;
/// Maximum byte range served by a single `ClientMsg::RequestHighlights` call.
pub const MAX_REQUEST_HIGHLIGHT_BYTES: usize = 512 * 1024;

/// Build a [`protocol::ServerMsg::SyntaxHighlights`] frame over
/// `[start_byte, end_byte)` from a `Buffer` and optional `highlights::Highlighter`.
pub fn build_syntax_highlights_from_parts(
    buf_id: BufferId,
    rev: u64,
    buffer: &crate::buffer::Buffer,
    highlighter: Option<&highlights::Highlighter>,
    language: Option<String>,
    start_byte: usize,
    end_byte: usize,
) -> protocol::ServerMsg {
    let total = buffer.len();
    let range_start = buffer.snap(start_byte.min(total));
    let range_end = buffer.snap(end_byte.min(total)).max(range_start);
    let spans = if let Some(hl) = highlighter
        && range_end > range_start
    {
        hl.spans_in(buffer.rope(), range_start..range_end)
            .into_iter()
            .filter_map(|s| {
                s.face.map(|face| protocol::WireHighlightSpan {
                    start: s.range.start,
                    end: s.range.end,
                    face: face.name().to_string(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    protocol::ServerMsg::SyntaxHighlights {
        buf_id,
        rev,
        range_start,
        range_end,
        spans,
        language,
    }
}

/// Maximum directory entries returned in a single `ServerMsg::DirectoryListing`.
pub const MAX_DIRECTORY_ENTRIES: usize = 2000;

/// List one host directory for `ClientMsg::ListDirectory`, filtering sensitive
/// paths via `exclude_patterns`, annotating git porcelain status when inside a
/// repository, and sorting directories before files (case-insensitive).
pub fn list_directory_entries(
    dir: &std::path::Path,
    exclude_patterns: &[String],
) -> Result<(String, Vec<protocol::WireDirEntry>), String> {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !resolved.is_dir() {
        return Err(format!("not a directory: {}", resolved.display()));
    }
    let dir_str = resolved.to_string_lossy().into_owned();
    let dir_base = resolved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dir_str.clone());
    if is_excluded_buffer(&dir_base, Some(&dir_str), exclude_patterns) {
        return Err("directory is excluded by host privacy rules".into());
    }

    // Best-effort git status map keyed by workdir-relative path (`/`-separated).
    let git_info: Option<(PathBuf, std::collections::HashMap<String, String>)> =
        gix::discover(&resolved).ok().and_then(|repo| {
            let workdir = repo.workdir()?.to_path_buf();
            let canon_workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
            let entries = crate::git::gix_status_entries(&repo).ok()?;
            let mut map = std::collections::HashMap::with_capacity(entries.len());
            for e in entries {
                map.insert(e.path, format!("{}{}", e.x, e.y));
            }
            Some((canon_workdir, map))
        });

    let read = std::fs::read_dir(&resolved)
        .map_err(|e| format!("failed to read directory {}: {e}", resolved.display()))?;
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let entry_path = item.path();
        let entry_str = entry_path.to_string_lossy().into_owned();
        if is_excluded_buffer(&name, Some(&entry_str), exclude_patterns) {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(&entry_path) {
            let cstr = canon.to_string_lossy();
            let cbase = canon
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cstr.to_string());
            if is_excluded_buffer(&cbase, Some(&cstr), exclude_patterns) {
                continue;
            }
        }
        let meta = std::fs::metadata(&entry_path).ok();
        let is_dir = meta
            .as_ref()
            .map(|m| m.is_dir())
            .unwrap_or_else(|| item.file_type().is_ok_and(|t| t.is_dir()));
        let size = if is_dir {
            0
        } else {
            meta.map(|m| m.len()).unwrap_or(0)
        };

        let git_status = git_info.as_ref().and_then(|(workdir, status_map)| {
            let rel = entry_path.strip_prefix(workdir).ok()?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if let Some(exact) = status_map.get(&rel_str) {
                return Some(exact.clone());
            }
            if is_dir {
                let prefix = format!("{rel_str}/");
                let mut found_untracked = false;
                for (k, v) in status_map {
                    if k.starts_with(&prefix) {
                        if v != "??" {
                            return Some(" M".to_string());
                        }
                        found_untracked = true;
                    }
                }
                if found_untracked {
                    return Some("??".to_string());
                }
            }
            None
        });

        entries.push(protocol::WireDirEntry {
            name,
            path: entry_str,
            is_dir,
            size,
            git_status,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
    });
    entries.truncate(MAX_DIRECTORY_ENTRIES);
    Ok((dir_str, entries))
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

/// Default per-user state directory for multiplexer profiles, certs, config, and hosts.
pub fn multiplexer_state_dir() -> PathBuf {
    crate::runtime::persistence_directory().join("multiplexer")
}

/// Default per-user cache directory for transient multiplexer files (such as QR PNGs).
pub fn multiplexer_cache_dir() -> PathBuf {
    if let Some(dir) = crate::util::cache_dir() {
        return dir.join("macros").join("multiplexer");
    }
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` is a trivial, always-safe POSIX syscall.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir()
            .join(format!("macros-{uid}"))
            .join("multiplexer")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("macros").join("multiplexer")
    }
}

/// Default sensitive-buffer exclusion globs (hidden from multiplexer unless explicitly
/// shared via `multiplexer-share-buffer`).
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
    "*multiplexer*",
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
        assert!(is_excluded_buffer("*multiplexer*", None, &pats));
        assert!(!is_excluded_buffer(
            "main.rs",
            Some("/proj/src/main.rs"),
            &pats
        ));
    }
}
