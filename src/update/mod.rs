//! Self-update.
//!
//! Mirrors the sigma updater, minus the license/JWT layer. macros has no
//! backend database: the "latest version" lives in a static `latest.json`
//! manifest the web deploy bakes from `Cargo.toml` (see
//! `web/scripts/gen-version.mjs`), served at `https://macros.dev/latest.json`.
//! Release artifacts and their `*.sha256` sidecars live on R2 behind
//! `https://downloads.macros.dev` (see `scripts/publish-release.mjs`).
//!
//! Flow:
//!   1. GET the manifest, parse `{ version, notes, downloads }`.
//!   2. semver-compare `version` against this build's `CARGO_PKG_VERSION`.
//!   3. If newer, download this platform's artifact and verify its SHA-256
//!      against the `<url>.sha256` sidecar, then:
//!      - macOS: verify the bundle's Team ID matches the running app's and
//!        atomically swap the running `.app` bundle in place ([`install`]).
//!        [`relaunch`] re-opens it once this process exits.
//!      - Windows: verify the `.msi`'s Authenticode signer matches the running
//!        exe's and stage it. [`relaunch`] waits for this process to exit (the
//!        exe is locked while it runs), runs the installer silently — one UAC
//!        prompt, since the MSI is per-machine — and re-opens the app.
//!      - Linux: install the `.deb`/`.rpm` matching the package manager that
//!        owns `/usr/bin/macros`, as root via `pkexec` (one polkit prompt).
//!        dpkg/rpm replace the binary by rename, so the running process is
//!        unaffected; [`relaunch`] re-opens it once this process exits.
//!
//! An install the updater can't verify or own — an unsigned dev build, a binary
//! not installed from our package — opens the downloads page instead.
//!
//! macOS also gets a launch-time check ([`needs_relocation`]) for a bundle
//! running off a read-only volume (a mounted DMG, or Gatekeeper's App
//! Translocation mount for a quarantined download); [`relocate`] copies it into
//! `/Applications` so future auto-updates can install.
//!
//! Every HTTP call is blocking (`net::http`); run them on gpui's
//! background executor, never the main thread.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// The version compiled into this build (`Cargo.toml` `[package].version`).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Where the latest-version manifest lives. Debug builds only: overridable via
/// `MACROS_UPDATE_MANIFEST` to point at a local `next dev` server. Release
/// builds ignore it, so the environment can't redirect the updater.
fn manifest_url() -> String {
    manifest_url_from(
        std::env::var("MACROS_UPDATE_MANIFEST").ok(),
        cfg!(debug_assertions),
    )
}

fn manifest_url_from(env_override: Option<String>, allow_override: bool) -> String {
    env_override
        .filter(|s| allow_override && !s.is_empty())
        .unwrap_or_else(|| "https://macros.dev/latest.json".to_string())
}

/// Stable per-`(os, arch)` key. Doubles as the manifest `downloads` key and the
/// artifact-name infix (`Macros-<key>-<version>.zip`).
pub fn platform_key() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos-aarch64",
        ("macos", "x86_64") => "macos-x86_64",
        ("windows", "x86_64") => "windows-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        _ => "unknown",
    }
}

/// The static manifest served at [`manifest_url`].
#[derive(Deserialize)]
struct Manifest {
    /// Latest released semver, e.g. `"0.2.0"`.
    version: String,
    /// Per-platform download URLs, keyed by [`platform_key`]-style strings
    /// (Linux adds a package suffix: `linux-x86_64-deb`).
    #[serde(default)]
    downloads: std::collections::HashMap<String, String>,
}

/// A newer release than this build, resolved from the manifest.
#[derive(Clone)]
pub struct UpdateAvailable {
    /// The latest version string from the manifest.
    pub version: String,
    /// The manifest's download URLs; [`install`] picks this platform's.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
        allow(dead_code)
    )]
    downloads: std::collections::HashMap<String, String>,
}

/// What [`install`] did, so the caller knows whether to relaunch.
pub enum InstallOutcome {
    /// The update is installed (macOS, Linux) or staged to install on exit
    /// (Windows); the caller should [`relaunch`] and quit.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
        allow(dead_code)
    )]
    Staged,
    /// The downloads page was opened in the browser; nothing to relaunch. Used
    /// when the running build can't be updated in place: an unsigned dev build,
    /// a Linux binary not installed from our package, or no artifact for this
    /// platform in the manifest.
    OpenedDownloadPage,
}

/// Where a build that can't update itself sends the user instead.
const DOWNLOAD_PAGE: &str = "https://macros.dev/download/";

/// Fetch the manifest and return a newer release if one exists. `Ok(None)` when
/// already current. Blocking — run off-thread.
pub fn check() -> Result<Option<UpdateAvailable>, String> {
    let body = http_get_string(&manifest_url())?;
    let manifest: Manifest =
        serde_json::from_str(&body).map_err(|e| format!("malformed update manifest: {e}"))?;

    let latest = semver::Version::parse(manifest.version.trim())
        .map_err(|e| format!("manifest version '{}' is not semver: {e}", manifest.version))?;
    let current = semver::Version::parse(current_version())
        .map_err(|e| format!("build version '{}' is not semver: {e}", current_version()))?;

    if latest <= current {
        return Ok(None);
    }

    Ok(Some(UpdateAvailable {
        version: manifest.version,
        downloads: manifest.downloads,
    }))
}

/// Like [`check`], but skips the network entirely unless at least 24h have
/// passed since the last check (recorded in the cache dir). Used for the
/// launch-time auto-check so every start doesn't hit the network. The manual
/// `check-for-updates` command calls [`check`] directly to force a check.
pub fn check_gated() -> Result<Option<UpdateAvailable>, String> {
    if !due_for_check() {
        return Ok(None);
    }
    // Record the attempt up front so a transient network error doesn't cause a
    // check on every subsequent launch.
    record_check_now();
    check()
}

/// Download + install the update for this platform.
///
/// Every platform downloads the artifact and verifies its SHA-256 against the
/// `<url>.sha256` sidecar first, then:
/// - macOS: verifies the extracted bundle's code signature and that its Team ID
///   matches the running app's, and swaps the `.app` bundle in place.
/// - Windows: verifies the `.msi`'s Authenticode signature and that its signer
///   matches the running exe's, and stages it for [`relaunch`] to run.
/// - Linux: installs the `.deb`/`.rpm` for the package manager that owns the
///   running binary, as root via `pkexec`.
///
/// and returns [`InstallOutcome::Staged`]. A build with nothing to verify the
/// update against (unsigned dev build, a binary not installed from our
/// package) never auto-installs: it opens the downloads page and returns
/// [`InstallOutcome::OpenedDownloadPage`].
///
/// `on_progress` is called with the download's percent complete (0–100) as bytes
/// arrive, so the caller can drive a progress indicator.
///
/// Blocking — run off-thread.
#[cfg(target_os = "macos")]
pub fn install(
    update: &UpdateAvailable,
    on_progress: impl FnMut(u8),
) -> Result<InstallOutcome, String> {
    let url = update
        .downloads
        .get(platform_key())
        .ok_or("the update manifest lists no macOS download")?;

    // The new bundle must be signed by the same team as this one. With no
    // team to pin to (unsigned dev build, not a bundle), there is nothing to
    // verify an update against — hand the user the download page instead.
    let Some(team_id) = macos::current_app_path()
        .ok()
        .and_then(|app| macos::team_id(&app))
    else {
        open_url(DOWNLOAD_PAGE)?;
        return Ok(InstallOutcome::OpenedDownloadPage);
    };

    let dest = cache_dir()?.join(format!("Macros-{}-{}.zip", platform_key(), update.version));

    let expected = fetch_sha256(url)?;
    download_verified(url, &expected, &dest, on_progress)?;
    macos::stage_in_place(&dest, &team_id)?;
    Ok(InstallOutcome::Staged)
}

#[cfg(target_os = "windows")]
pub fn install(
    update: &UpdateAvailable,
    on_progress: impl FnMut(u8),
) -> Result<InstallOutcome, String> {
    // The installer must be signed by the same publisher as this exe. An
    // unsigned exe (dev build) has nothing to pin to; no MSI for this arch
    // (e.g. arm64) has nothing to install.
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let (Some(signer), Some(url)) = (
        windows::authenticode_signer(&exe),
        update.downloads.get(platform_key()),
    ) else {
        open_url(DOWNLOAD_PAGE)?;
        return Ok(InstallOutcome::OpenedDownloadPage);
    };

    let fallback = format!("Macros-{}-{}.msi", platform_key(), update.version);
    let dest = cache_dir()?.join(artifact_file_name(url, "msi").unwrap_or(fallback));

    let expected = fetch_sha256(url)?;
    download_verified(url, &expected, &dest, on_progress)?;
    match windows::authenticode_signer(&dest) {
        Some(s) if s == signer => {}
        Some(s) => {
            let _ = std::fs::remove_file(&dest);
            return Err(format!("the update is signed by {s}, expected {signer}"));
        }
        None => {
            let _ = std::fs::remove_file(&dest);
            return Err("the update's signature is missing or invalid".to_string());
        }
    }
    windows::stage(dest);
    Ok(InstallOutcome::Staged)
}

#[cfg(target_os = "linux")]
pub fn install(
    update: &UpdateAvailable,
    on_progress: impl FnMut(u8),
) -> Result<InstallOutcome, String> {
    // Only a binary our own .deb/.rpm installed is ours to replace; a cargo
    // build, tarball or distro repackage gets the download page instead.
    let kind = linux::installed_package();
    let url = kind.and_then(|k| {
        update
            .downloads
            .get(&format!("{}-{}", platform_key(), k.ext()))
    });
    let (Some(kind), Some(url)) = (kind, url) else {
        open_url(DOWNLOAD_PAGE)?;
        return Ok(InstallOutcome::OpenedDownloadPage);
    };

    let fallback = format!(
        "macros-{}-{}.{}",
        update.version,
        platform_key(),
        kind.ext()
    );
    let dest = cache_dir()?.join(artifact_file_name(url, kind.ext()).unwrap_or(fallback));

    let expected = fetch_sha256(url)?;
    download_verified(url, &expected, &dest, on_progress)?;
    // Artifact-level signature check (mirror of the macOS Team-ID and
    // Windows Authenticode pins): the package is about to run as root.
    linux::verify_artifact_signature(url, &dest)?;
    let result = linux::install_package(kind, &dest);
    let _ = std::fs::remove_file(&dest);
    result?;
    Ok(InstallOutcome::Staged)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn install(
    _update: &UpdateAvailable,
    _on_progress: impl FnMut(u8),
) -> Result<InstallOutcome, String> {
    open_url(DOWNLOAD_PAGE)?;
    Ok(InstallOutcome::OpenedDownloadPage)
}

/// Set once a relaunch helper is running, so a second [`relaunch`] (the
/// `check-for-updates` command spawns one, then the quit-and-relaunch path
/// asks again) doesn't start a second helper — on Windows, a second installer.
static RELAUNCH_SPAWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// After [`InstallOutcome::Staged`], spawn the detached helper that finishes
/// the update once this process exits (Windows: runs the staged installer) and
/// re-opens the app. The caller quits immediately afterward. Idempotent.
pub fn relaunch() -> Result<(), String> {
    use std::sync::atomic::Ordering;
    if RELAUNCH_SPAWNED.load(Ordering::SeqCst) {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    macos::relaunch()?;
    #[cfg(target_os = "windows")]
    windows::relaunch()?;
    #[cfg(target_os = "linux")]
    linux::relaunch()?;
    RELAUNCH_SPAWNED.store(true, Ordering::SeqCst);
    Ok(())
}

/// Per-user cache dir for staged downloads (`~/Library/Caches/macros/updates`,
/// `~/.cache/macros/updates`, `%LOCALAPPDATA%\macros\updates`).
fn cache_dir() -> Result<std::path::PathBuf, String> {
    let d = crate::util::cache_dir()
        .ok_or("no cache dir")?
        .join("macros")
        .join("updates");
    std::fs::create_dir_all(&d).map_err(|e| format!("creating {d:?}: {e}"))?;
    Ok(d)
}

/// The artifact's own file name (the last path segment of `url`), if it is a
/// plain `[A-Za-z0-9._-]` name ending in `.<ext>` — installers key off the
/// extension, and the name ends up on a command line.
#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
fn artifact_file_name(url: &str, ext: &str) -> Option<String> {
    let name = url.split(['?', '#']).next()?.rsplit('/').next()?;
    let plain = !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    (plain && name.ends_with(&format!(".{ext}"))).then(|| name.to_string())
}

/// True when the running bundle sits somewhere that blocks in-place self-update
/// and we should offer to reinstall into the system app dir. macOS: a read-only
/// volume (mounted DMG / App Translocation). Always false elsewhere, and false
/// for non-bundled dev builds (`cargo run`).
pub fn needs_relocation() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::needs_move_to_applications()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Copy the running bundle into `/Applications`, strip quarantine, and spawn a
/// helper that relaunches from there once this process exits. The caller quits
/// on success. macOS only.
pub fn relocate() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::move_to_applications()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("relocation is only supported on macOS".to_string())
    }
}

mod download;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod semver;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
use download::MAX_DOWNLOAD_BYTES;
use download::{download_verified, fetch_sha256, http_get_string, record_check_now};
pub use download::{due_for_check, open_url};

#[cfg(test)]
mod tests {
    use super::*;

    /// Serve one connection on a fresh port with the raw `response` (read the
    /// request head first so the client isn't reset mid-send); returns the URL.
    fn serve_once(response: Vec<u8>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!(
            "http://127.0.0.1:{}/a",
            listener.local_addr().unwrap().port()
        );
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let _ = conn.write_all(&response);
        });
        url
    }

    fn ok_response(body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    fn temp_dest(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("macros-dl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("artifact.zip")
    }

    #[test]
    fn http_get_string_reads_body_and_fails_on_error_status() {
        assert_eq!(
            http_get_string(&serve_once(ok_response(b"{\"v\":1}"))).unwrap(),
            "{\"v\":1}"
        );
        let missing = serve_once(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope"
                .to_vec(),
        );
        assert!(http_get_string(&missing).is_err());
    }

    #[test]
    fn download_verified_writes_on_match_and_reports_progress() {
        use sha2::{Digest, Sha256};
        let body = vec![7u8; 200 * 1024];
        let sha = crate::util::hex_encode(Sha256::digest(&body));
        let dest = temp_dest("ok");
        let mut pcts = Vec::new();
        download_verified(&serve_once(ok_response(&body)), &sha, &dest, |p| {
            pcts.push(p)
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!dest.with_extension("partial").exists());
        assert_eq!(
            pcts.last(),
            Some(&100),
            "progress from Content-Length: {pcts:?}"
        );
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn download_verified_rejects_bad_checksum_error_status_and_oversize() {
        let dest = temp_dest("bad");
        let url = serve_once(ok_response(b"tampered"));
        let err = download_verified(&url, &"0".repeat(64), &dest, |_| {}).unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert!(!dest.exists() && !dest.with_extension("partial").exists());

        // A 404 page must not be "downloaded" and checksummed as the artifact.
        let url = serve_once(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope"
                .to_vec(),
        );
        let err = download_verified(&url, &"0".repeat(64), &dest, |_| {}).unwrap_err();
        assert!(err.starts_with("GET "), "{err}");

        // A declared length over the cap is refused before reading the body.
        let url = serve_once(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_DOWNLOAD_BYTES + 1
            )
            .into_bytes(),
        );
        let err = download_verified(&url, &"0".repeat(64), &dest, |_| {}).unwrap_err();
        assert!(err.contains("over the"), "{err}");
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn manifest_override_only_when_allowed() {
        let default = "https://macros.dev/latest.json";
        let local = Some("http://localhost:3000/latest.json".to_string());
        assert_eq!(manifest_url_from(local.clone(), false), default);
        assert_eq!(
            manifest_url_from(local, true),
            "http://localhost:3000/latest.json"
        );
        assert_eq!(manifest_url_from(Some(String::new()), true), default);
        assert_eq!(manifest_url_from(None, true), default);
    }

    #[test]
    fn artifact_file_name_takes_plain_names_with_the_right_extension() {
        let base = "https://downloads.macros.dev";
        assert_eq!(
            artifact_file_name(&format!("{base}/macros_0.7.0_amd64.deb"), "deb").as_deref(),
            Some("macros_0.7.0_amd64.deb")
        );
        assert_eq!(
            artifact_file_name(
                &format!("{base}/Macros-windows-x86_64-0.7.0.msi?x=1"),
                "msi"
            )
            .as_deref(),
            Some("Macros-windows-x86_64-0.7.0.msi")
        );
        // Wrong extension, odd characters, and dotfiles are refused.
        assert_eq!(artifact_file_name(&format!("{base}/a.rpm"), "deb"), None);
        assert_eq!(
            artifact_file_name(&format!("{base}/a%20b.deb"), "deb"),
            None
        );
        assert_eq!(artifact_file_name(&format!("{base}/.deb"), "deb"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dpkg_owner_matches_only_our_package() {
        assert!(linux::dpkg_owner_is_ours("macros: /usr/bin/macros\n"));
        assert!(linux::dpkg_owner_is_ours("macros:amd64: /usr/bin/macros\n"));
        assert!(linux::dpkg_owner_is_ours(
            "other, macros: /usr/bin/macros\n"
        ));
        assert!(!linux::dpkg_owner_is_ours(
            "macros-extra: /usr/bin/macros\n"
        ));
        assert!(!linux::dpkg_owner_is_ours(""));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn admin_swap_rolls_back_when_the_new_bundle_cannot_move_in() {
        let dir = std::env::temp_dir().join(format!("macros-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Macros.app")).unwrap();
        std::fs::write(dir.join("Macros.app/marker"), "old").unwrap();
        let q = |name: &str| format!("'{}'", dir.join(name).display());
        // The new bundle doesn't exist, so its `mv` fails.
        let cmd = macos::admin_swap_command(&q("Macros.app.bak"), &q("Macros.app"), &q("New.app"));
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .status()
            .unwrap();
        assert!(!status.success(), "a failed swap must report failure");
        assert_eq!(
            std::fs::read_to_string(dir.join("Macros.app/marker")).unwrap(),
            "old",
            "the old bundle is restored"
        );
        // And the happy path swaps + cleans up the backup.
        std::fs::create_dir_all(dir.join("New.app")).unwrap();
        std::fs::write(dir.join("New.app/marker"), "new").unwrap();
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(dir.join("Macros.app/marker")).unwrap(),
            "new"
        );
        assert!(!dir.join("Macros.app.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parses_codesign_team_id() {
        let signed = "Executable=/Applications/Macros.app/Contents/MacOS/macros\n\
                      Identifier=dev.macros\nFormat=app bundle with Mach-O thin (arm64)\n\
                      TeamIdentifier=ABCDE12345\nSealed Resources version=2\n";
        assert_eq!(macos::parse_team_id(signed).as_deref(), Some("ABCDE12345"));
        let adhoc = "Signature=adhoc\nTeamIdentifier=not set\n";
        assert_eq!(macos::parse_team_id(adhoc), None);
        assert_eq!(
            macos::parse_team_id("code object is not signed at all"),
            None
        );
    }
}
