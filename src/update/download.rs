//! HTTP download, SHA-256 verification, and once-per-day check gate.

use super::*;

// ── HTTP ─────────────────────────────────────────────────────────────────────

/// A blocking HTTP agent with sane timeouts and a descriptive User-Agent
/// (see [`net::download_agent`]).
pub(super) fn agent() -> net::http::HttpAgent {
    net::download_agent(&format!(
        "Macros/{} ({})",
        current_version(),
        std::env::consts::OS
    ))
}

/// GET `url` and return the body as a string (for the small JSON manifest /
/// sidecar).
pub(super) fn http_get_string(url: &str) -> Result<String, String> {
    agent()
        .get(url)
        .map_err(|e| format!("GET {url}: {e}"))?
        .read_to_string()
        .map_err(|e| format!("reading {url}: {e}"))
}

/// Like [`http_get_string`], but refuses bodies past `max` bytes. Sidecar
/// responses are tens of bytes; a hostile origin must not be able to stream
/// an unbounded body into memory through them.
pub(super) fn http_get_string_capped(url: &str, max: usize) -> Result<String, String> {
    let bytes = agent()
        .get(url)
        .map_err(|e| format!("GET {url}: {e}"))?
        .read_to_vec_capped(max)
        .map_err(|e| format!("reading {url}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Sidecar bodies (`.sha256`, `.sig`) are tens of bytes; 64 KiB is generous.
const SIDECAR_MAX_BYTES: usize = 64 << 10;

/// Fetch and parse the `<url>.sha256` sidecar. Accepts either a bare 64-hex
/// digest or `sha256:<hex>` / `<hex>  <filename>` (sha256sum) formats — the
/// first 64-hex token wins.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
pub(super) fn fetch_sha256(url: &str) -> Result<String, String> {
    let body = http_get_string_capped(&format!("{url}.sha256"), SIDECAR_MAX_BYTES)?;
    let token = body
        .split_whitespace()
        .map(|t| t.strip_prefix("sha256:").unwrap_or(t))
        .find(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("no sha256 digest in {url}.sha256"))?;
    Ok(token.to_lowercase())
}

/// Fetch and parse the `<url>.sig` sidecar: a 128-hex-char ed25519 signature
/// over the artifact bytes (the release pipeline writes `sig.hex`-style, one
/// token per line). Unlike the SHA-256 sidecar, this only matters when a
/// release-signing key was embedded at build time (see
/// `linux::RELEASE_PUBKEY_HEX`).
#[cfg(target_os = "linux")]
pub(super) fn fetch_signature(url: &str) -> Result<Vec<u8>, String> {
    let body = http_get_string_capped(&format!("{url}.sig"), SIDECAR_MAX_BYTES)?;
    parse_signature_body(&body).map_err(|e| format!("{url}.sig: {e}"))
}

/// Parse the 128-hex-char ed25519 signature out of a `.sig` sidecar body.
#[cfg(target_os = "linux")]
fn parse_signature_body(body: &str) -> Result<Vec<u8>, String> {
    let token = body
        .split_whitespace()
        .find(|t| t.len() == 128 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "no 128-hex-char ed25519 signature".to_string())?;
    crate::util::hex_decode(token.to_ascii_lowercase())
}

/// Hard cap on a downloaded artifact so a poisoned CDN can't fill the disk
/// before the checksum mismatch fires. Well above any real macros artifact.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
pub(super) const MAX_DOWNLOAD_BYTES: u64 = 500 * 1024 * 1024;

/// Stream `url` to `dest`, hashing as we go. Writes to `<dest>.partial` and only
/// renames to `dest` once the SHA-256 matches `expected_sha256_hex`. Refuses
/// non-`https` URLs (except `http` in debug builds, for local dev servers).
///
/// `on_progress` receives the percent complete (0–100) each time it advances by a
/// whole point, computed from the `Content-Length`; if the server sends no length
/// it is never called (the caller leaves its indicator indeterminate).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
pub(super) fn download_verified(
    url: &str,
    expected_sha256_hex: &str,
    dest: &Path,
    mut on_progress: impl FnMut(u8),
) -> Result<(), String> {
    use sha2::{Digest, Sha256};

    let lc = url.to_ascii_lowercase();
    let scheme_ok =
        lc.starts_with("https://") || (cfg!(debug_assertions) && lc.starts_with("http://"));
    if !scheme_ok {
        return Err(format!("refusing to download from non-https url: {url}"));
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("creating cache dir: {e}"))?;
    }
    let partial = dest.with_extension("partial");
    let _ = std::fs::remove_file(&partial);

    let resp = agent().get(url).map_err(|e| format!("GET {url}: {e}"))?;

    let total = resp.content_length;
    if let Some(len) = total
        && len > MAX_DOWNLOAD_BYTES
    {
        return Err(format!(
            "update artifact is {len} bytes, over the {MAX_DOWNLOAD_BYTES}-byte cap"
        ));
    }

    let mut reader = resp.into_reader();
    let mut file =
        std::fs::File::create(&partial).map_err(|e| format!("creating {partial:?}: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut written: u64 = 0;
    let mut last_pct: u8 = 0;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("reading {url}: {e}"))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_DOWNLOAD_BYTES {
            let _ = std::fs::remove_file(&partial);
            return Err(format!(
                "update artifact exceeded the {MAX_DOWNLOAD_BYTES}-byte cap"
            ));
        }
        // Report progress only when the whole-percent figure advances, so the
        // callback (and any channel behind it) isn't spammed every 64 KiB.
        if let Some(total) = total.filter(|t| *t > 0) {
            let pct = ((written.min(total) * 100) / total) as u8;
            if pct != last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        }
        hasher.update(&buf[..n]);
        use std::io::Write;
        file.write_all(&buf[..n])
            .map_err(|e| format!("writing {partial:?}: {e}"))?;
    }
    file.sync_all()
        .map_err(|e| format!("flushing {partial:?}: {e}"))?;
    drop(file);

    let actual = crate::util::hex_encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256_hex) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "checksum mismatch: expected {expected_sha256_hex}, got {actual}"
        ));
    }
    std::fs::rename(&partial, dest).map_err(|e| format!("finalizing download: {e}"))?;
    Ok(())
}

/// Open `url` in the user's default browser. Used when a build can't update
/// itself in place (see [`InstallOutcome::OpenedDownloadPage`]).
pub fn open_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() || url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("refusing to open invalid URL".into());
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:"))
    {
        return Err(format!("unsupported URL scheme: {url}"));
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("/usr/bin/open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        // Avoid `cmd /C start`, which interprets `&`, `|`, `^`, `%` as shell
        // metacharacters (breaking query strings and permitting injection).
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        crate::util::HideConsole::hide_console(&mut c);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let mut child = cmd.spawn().map_err(|e| format!("opening {url}: {e}"))?;
    // The opener hands off to the browser and exits; reap it so it doesn't
    // linger as a zombie for the rest of the session.
    std::thread::spawn(move || child.wait());
    Ok(())
}

// ── Once-per-day gate ────────────────────────────────────────────────────────

/// Stamp file recording the last auto-check time (unix seconds).
pub(super) fn last_check_path() -> Option<std::path::PathBuf> {
    Some(
        crate::util::cache_dir()?
            .join("macros")
            .join("last-update-check"),
    )
}

/// Minimum interval between launch-time auto-checks.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

pub fn due_for_check() -> bool {
    let Some(path) = last_check_path() else {
        return true;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return true; // never checked
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    modified
        .elapsed()
        .map_or(true, |elapsed| elapsed >= CHECK_INTERVAL) // clock moved backwards → just check
}

pub(super) fn record_check_now() {
    if let Some(path) = last_check_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Touch: contents don't matter, only the mtime.
        let _ = std::fs::write(&path, current_version().as_bytes());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod sig_tests {
    use super::parse_signature_body;

    #[test]
    fn parses_hex_signature_token() {
        let hex = "ab".repeat(64);
        let sig = parse_signature_body(&format!("comment\n{hex}\n")).unwrap();
        assert_eq!(sig, vec![0xab; 64]);
        // Uppercase is accepted and normalized.
        let sig = parse_signature_body(&hex.to_uppercase()).unwrap();
        assert_eq!(sig, vec![0xab; 64]);
    }

    #[test]
    fn rejects_short_or_non_hex_bodies() {
        // 64 chars = a sha256 digest, not a signature — must not be accepted.
        let short = "ab".repeat(32);
        assert!(parse_signature_body(&short).is_err());
        assert!(parse_signature_body(&"zz".repeat(64)).is_err());
        assert!(parse_signature_body("").is_err());
    }
}
