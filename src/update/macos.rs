//! Real in-place self-update via `.app` bundle swap. macOS's BSD layer keeps
//! the running process's inodes alive after the bundle is renamed, so the
//! swap-while-running technique is safe (Sparkle and friends do the same).
//! Ported from sigma's `crates/licensing/src/platform/macos.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::cache_dir;

/// Path to the running `Macros.app` bundle. Errors for non-bundled dev
/// builds (`cargo run`), which therefore never trigger update/relocation.
pub fn current_app_path() -> Result<PathBuf, String> {
    let mut p = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    // current_exe is .../Macros.app/Contents/MacOS/macros — walk up to `.app`.
    while p.extension().and_then(|s| s.to_str()) != Some("app") {
        if !p.pop() {
            return Err("not running from a .app bundle".to_string());
        }
    }
    Ok(p)
}

/// The Team ID a bundle is signed with, via `codesign -dv`; `None` when it
/// is unsigned, ad-hoc signed, or codesign fails.
pub fn team_id(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(app)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // codesign prints its display info on stderr.
    parse_team_id(&String::from_utf8_lossy(&out.stderr))
}

/// Pull `TeamIdentifier=<id>` out of `codesign -dv` output (`not set` for
/// ad-hoc signatures → `None`).
pub(super) fn parse_team_id(display: &str) -> Option<String> {
    display
        .lines()
        .find_map(|l| l.trim().strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "not set")
        .map(str::to_string)
}

/// Refuse `app` unless its signature verifies (deep, strict) and it is
/// signed by `expected_team`.
fn verify_signature(app: &Path, expected_team: &str) -> Result<(), String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .output()
        .map_err(|e| format!("codesign: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the update's code signature is invalid: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    match team_id(app) {
        Some(team) if team == expected_team => Ok(()),
        Some(team) => Err(format!(
            "the update is signed by team {team}, expected {expected_team}"
        )),
        None => Err("the update has no signing team".to_string()),
    }
}

/// Extract the verified `downloaded` zip, check the bundle is signed by
/// `team_id`, and atomically swap its `Macros.app` into the running
/// bundle's location.
pub fn stage_in_place(downloaded: &Path, team_id: &str) -> Result<(), String> {
    let app_path = current_app_path()?;
    // A bundle on a read-only volume (DMG / App Translocation mount) can't be
    // swapped in place — fail with an actionable message up front.
    if volume_is_read_only(&app_path) {
        return Err("Macros is running from a read-only location — move it to \
             /Applications first, then update."
            .to_string());
    }
    let staging = cache_dir()?.join(format!("staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("creating staging dir: {e}"))?;

    // 1. Extract.
    let status = Command::new("/usr/bin/unzip")
        .args(["-q", "-o"])
        .arg(downloaded)
        .arg("-d")
        .arg(&staging)
        .status()
        .map_err(|e| format!("unzip: {e}"))?;
    if !status.success() {
        return Err("failed to extract the update archive".to_string());
    }
    let new_app = staging.join("Macros.app");
    if !new_app.exists() {
        return Err("update archive did not contain Macros.app".to_string());
    }
    // Defense-in-depth against zip-slip: the extracted bundle must
    // canonicalize to a path strictly under the staging directory.
    let staging_canon =
        std::fs::canonicalize(&staging).map_err(|e| format!("canonicalize staging: {e}"))?;
    let new_app_canon =
        std::fs::canonicalize(&new_app).map_err(|e| format!("canonicalize new app: {e}"))?;
    if !new_app_canon.starts_with(&staging_canon) {
        return Err("update archive escaped the staging directory".to_string());
    }

    // 2. Verify the code signature and signing team. The SHA-256 only ties
    //    the archive to the manifest host; this ties it to our identity.
    if let Err(e) = verify_signature(&new_app, team_id) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    // 3. Only now strip quarantine — BEFORE the swap so an early relaunch
    //    from Finder doesn't trip Gatekeeper.
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&new_app)
        .status();

    // 4. Swap the bundle in place. Destroying the old inode after the swap
    //    lets a pinned Dock alias re-bind to the new bundle at the same path
    //    instead of chasing the old inode (the "duplicate Dock icon" bug).
    let needs_admin = app_path.starts_with("/Applications") && !writable_by_me(&app_path);

    if needs_admin {
        // `mv old → bak; mv new → old; rm -rf bak` (rolling `bak` back if
        // the second move fails), quoted by AppleScript's `quoted form of`
        // (shell-injection-safe for any path).
        let bak = app_path.with_extension("app.bak");
        let bak_lit = applescript_string_literal(&bak.to_string_lossy());
        let app_lit = applescript_string_literal(&app_path.to_string_lossy());
        let new_lit = applescript_string_literal(&new_app.to_string_lossy());
        let shell = admin_swap_command(r#"" & b & ""#, r#"" & a & ""#, r#"" & n & ""#);
        let script = format!(
            "set b to quoted form of {bak_lit}\n\
             set a to quoted form of {app_lit}\n\
             set n to quoted form of {new_lit}\n\
             do shell script \"{shell}\" with administrator privileges"
        );
        let status = Command::new("osascript")
            .arg("-e")
            .arg(script)
            .status()
            .map_err(|e| format!("osascript: {e}"))?;
        if !status.success() {
            return Err("failed to install the update (admin step)".to_string());
        }
    } else {
        match renamex_swap(&new_app, &app_path) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&staging);
            }
            Err(_) => {
                // Fallback if `renamex_np` is unavailable: move the old bundle
                // aside *into staging* (not a sibling `.app.bak` the Dock alias
                // would chase), move the new one in, then delete the old.
                let aside = staging.join("old-Macros.app");
                let _ = std::fs::remove_dir_all(&aside);
                std::fs::rename(&app_path, &aside)
                    .map_err(|e| format!("moving old bundle aside: {e}"))?;
                if let Err(e) = std::fs::rename(&new_app, &app_path) {
                    let _ = std::fs::rename(&aside, &app_path); // roll back
                    return Err(format!("swapping in the new bundle: {e}"));
                }
                let _ = std::fs::remove_dir_all(&staging);
            }
        }
    }
    Ok(())
}

/// Spawn the detached re-open helper. The swap already happened in
/// `stage_in_place`, so this just waits for our pid to exit then re-opens.
pub fn relaunch() -> Result<(), String> {
    let app_path = current_app_path()?;
    spawn_reopen_helper(&app_path)
}

/// True if the running bundle is on a read-only volume.
pub fn needs_move_to_applications() -> bool {
    current_app_path().is_ok_and(|p| volume_is_read_only(&p))
}

/// Copy the running bundle into `/Applications` (replacing any existing
/// copy), strip quarantine, and spawn a helper to relaunch from there.
pub fn move_to_applications() -> Result<(), String> {
    let src = current_app_path()?;
    let file_name = src.file_name().ok_or("bundle has no file name")?.to_owned();
    let dest = Path::new("/Applications").join(&file_name);

    // Stage a copy first: `src` may be a translocation view *backed by*
    // `dest`, so nothing at the destination may be touched until the running
    // bundle has been fully copied out.
    let staging = cache_dir()?.join(format!("move-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("creating staging dir: {e}"))?;
    let staged = staging.join(&file_name);

    // `ditto` preserves the code signature, resource forks, and permissions.
    let status = Command::new("/usr/bin/ditto")
        .arg(&src)
        .arg(&staged)
        .status()
        .map_err(|e| format!("ditto: {e}"))?;
    if !status.success() {
        return Err("failed to copy the app bundle".to_string());
    }
    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&staged)
        .status();

    // Install: replace whatever sits at `dest`. Try as the current user
    // first; fall back to an admin-privileged shell if /Applications isn't
    // ours to touch.
    let direct = (|| -> std::io::Result<()> {
        match dest.symlink_metadata() {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&dest)?,
            Ok(_) => std::fs::remove_file(&dest)?,
            Err(_) => {}
        }
        let status = Command::new("/usr/bin/ditto")
            .arg(&staged)
            .arg(&dest)
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("ditto into /Applications failed"));
        }
        Ok(())
    })();
    if direct.is_err() {
        let staged_lit = applescript_string_literal(&staged.to_string_lossy());
        let dest_lit = applescript_string_literal(&dest.to_string_lossy());
        let script = format!(
            "set s to quoted form of {staged_lit}\n\
             set d to quoted form of {dest_lit}\n\
             do shell script \"rm -rf \" & d & \" && /usr/bin/ditto \" & s & \" \" & d with administrator privileges"
        );
        let status = Command::new("osascript")
            .arg("-e")
            .arg(script)
            .status()
            .map_err(|e| format!("osascript: {e}"))?;
        if !status.success() {
            return Err("failed to move Macros to /Applications".to_string());
        }
    }
    let _ = std::fs::remove_dir_all(&staging);

    spawn_reopen_helper(&dest)
}

/// Spawn a detached helper that waits for *this* process to fully exit, then
/// `open`s `app_path`. Plain `open` (not `open -n`) lets Launch Services
/// re-bind the user's existing pinned Dock tile. The poll loop avoids racing
/// the still-quitting old instance. Reparented to launchd, it outlives us.
fn spawn_reopen_helper(app_path: &Path) -> Result<(), String> {
    let pid = std::process::id();
    let script = format!(
        "while /bin/kill -0 {pid} 2>/dev/null; do /bin/sleep 0.2; done; exec /usr/bin/open \"$1\""
    );
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        // App path as `$1` (after the `sh` placeholder for `$0`) so it needs
        // no shell quoting regardless of spaces/quotes.
        .arg("sh")
        .arg(app_path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("spawning relaunch helper: {e}"))
}

/// The shell command behind the admin bundle swap, over already-quoted
/// `bak` / `app` / `new` operands: move the old bundle aside, move the new
/// one in — restoring the old one if that fails, so a failed update never
/// leaves the app missing — then delete the old one.
pub(super) fn admin_swap_command(bak: &str, app: &str, new: &str) -> String {
    format!(
        "rm -rf {bak} && mv {app} {bak} && {{ mv {new} {app} || {{ mv {bak} {app}; exit 1; }}; }} && rm -rf {bak}"
    )
}

/// Can this process swap the bundle at `path` without admin rights? The
/// rename needs write permission on the containing directory (and, for a
/// directory moved by rename, on the bundle itself). `access(2)` checks
/// against our real uid/gid, so a root-owned bundle with the owner-write
/// bit set no longer looks writable to a regular user.
fn writable_by_me(path: &Path) -> bool {
    path.parent().is_some_and(crate::save::writable) && crate::save::writable(path)
}

/// True if the filesystem holding `path` is mounted read-only. Mode bits on
/// DMG / App-Translocation volumes still claim writability, so the mount
/// flags are the only reliable signal.
fn volume_is_read_only(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `libc::statfs` is a plain C struct of integers and byte
    // arrays, for which the all-zero bit pattern is a valid value.
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated string and `sfs` is a valid
    // out-pointer; `statfs` only writes into it on success.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut sfs) };
    rc == 0 && (sfs.f_flags & libc::MNT_RDONLY as u32) != 0
}

/// Atomically exchange the directory entries at `from` and `to` via
/// `renamex_np(2)` with `RENAME_SWAP` (macOS 10.12+). No window where either
/// path is missing.
fn renamex_swap(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from_c = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"))?;

    // SAFETY: both pointers are valid NUL-terminated C strings that outlive
    // the call; `renamex_np` only reads them.
    let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_SWAP) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Wrap `s` in AppleScript double quotes, escaping `\` and `"`. AppleScript
/// string literals recognise only `\\` and `\"` inside `"..."`.
fn applescript_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
