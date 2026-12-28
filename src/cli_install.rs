//! Register or remove the `macros` CLI command on the user's `PATH`.
//!
//! - **macOS:** symlinks `/usr/local/bin/macros` to the running binary (using
//!   an AppleScript administrator prompt if `/usr/local/bin` requires root).
//! - **Linux / BSD:** detects system package installs (`/usr/bin/macros`) and
//!   otherwise symlinks `~/.local/bin/macros`.
//! - **Windows:** checks whether the executable's directory is already on
//!   `PATH` (the MSI registers `%ProgramFiles%\Macros` automatically) and
//!   otherwise appends it to the user's `HKCU\Environment` `Path`.

use std::path::{Path, PathBuf};

/// Result of installing or removing the `macros` CLI command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed {
        path: PathBuf,
        target: PathBuf,
        note: Option<String>,
    },
    AlreadyInstalled {
        path: PathBuf,
    },
    Removed {
        path: PathBuf,
    },
    NotInstalled {
        path: PathBuf,
    },
}

impl InstallOutcome {
    /// Human-readable status line suitable for the echo area or CLI stdout.
    pub fn message(&self) -> String {
        match self {
            Self::Installed { path, target, note } => {
                let mut msg = format!(
                    "Installed 'macros' at {} -> {}",
                    path.display(),
                    target.display()
                );
                if let Some(note) = note {
                    msg.push_str(" (");
                    msg.push_str(note);
                    msg.push(')');
                }
                msg
            }
            Self::AlreadyInstalled { path } => {
                format!("'macros' is already installed at {}", path.display())
            }
            Self::Removed { path } => {
                format!("Removed 'macros' CLI at {}", path.display())
            }
            Self::NotInstalled { path } => {
                format!("'macros' CLI is not installed at {}", path.display())
            }
        }
    }
}

/// Resolve the canonical path of the executable to link against.
pub(crate) fn resolve_cli_executable(current_exe: &Path) -> PathBuf {
    std::fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf())
}

/// Whether `dir` already appears in a `PATH`-formatted string.
pub(crate) fn dir_in_path(dir: &Path, path_env: &str) -> bool {
    let target = normalize_dir_for_path(dir);
    std::env::split_paths(path_env).any(|entry| {
        let entry_norm = normalize_dir_for_path(&entry);
        #[cfg(windows)]
        {
            entry_norm.eq_ignore_ascii_case(&target)
        }
        #[cfg(not(windows))]
        {
            entry_norm == target
        }
    })
}

fn normalize_dir_for_path(dir: &Path) -> String {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        raw.into_owned()
    } else {
        trimmed.to_string()
    }
}

/// POSIX single-quote a string for safe embedding in a shell command.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn shell_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Escape a string for inclusion inside an AppleScript double-quoted string.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Install or update a Unix symlink at `link_path` pointing to `exe`.
///
/// Refuses to overwrite an existing non-symlink file that does not already
/// resolve to `exe`, preventing accidental clobbering of unrelated binaries.
#[cfg(unix)]
pub(crate) fn install_symlink_at(exe: &Path, link_path: &Path) -> std::io::Result<InstallOutcome> {
    let exe_canon = resolve_cli_executable(exe);

    match std::fs::symlink_metadata(link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if let Ok(existing_target) = std::fs::read_link(link_path) {
                let resolved_existing = if existing_target.is_absolute() {
                    existing_target
                } else if let Some(parent) = link_path.parent() {
                    parent.join(existing_target)
                } else {
                    existing_target
                };
                if resolve_cli_executable(&resolved_existing) == exe_canon {
                    return Ok(InstallOutcome::AlreadyInstalled {
                        path: link_path.to_path_buf(),
                    });
                }
            }
            std::fs::remove_file(link_path)?;
        }
        Ok(_) => {
            if resolve_cli_executable(link_path) == exe_canon {
                return Ok(InstallOutcome::AlreadyInstalled {
                    path: link_path.to_path_buf(),
                });
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "{} already exists and is not a symlink to Macros",
                    link_path.display()
                ),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = link_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
        }
        Err(e) => return Err(e),
    }

    std::os::unix::fs::symlink(&exe_canon, link_path)?;
    Ok(InstallOutcome::Installed {
        path: link_path.to_path_buf(),
        target: exe_canon,
        note: None,
    })
}

/// Remove a Unix symlink at `link_path` if (and only if) it is a symlink
/// pointing to a `macros` binary.
#[cfg(unix)]
pub(crate) fn uninstall_symlink_at(link_path: &Path) -> std::io::Result<InstallOutcome> {
    let meta = match std::fs::symlink_metadata(link_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(InstallOutcome::NotInstalled {
                path: link_path.to_path_buf(),
            });
        }
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_symlink() {
        return Err(std::io::Error::other(format!(
            "{} is not a symlink; refusing to remove it",
            link_path.display()
        )));
    }
    let target = std::fs::read_link(link_path)?;
    let target_name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !target_name.contains("macros") {
        return Err(std::io::Error::other(format!(
            "{} points to {}, not Macros; refusing to remove it",
            link_path.display(),
            target.display()
        )));
    }
    std::fs::remove_file(link_path)?;
    Ok(InstallOutcome::Removed {
        path: link_path.to_path_buf(),
    })
}

#[cfg(target_os = "macos")]
fn run_macos_admin_shell(shell_cmd: &str) -> Result<(), String> {
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        applescript_escape(shell_cmd)
    );
    let output = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|e| format!("failed to run osascript: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err("administrator authorization cancelled".to_string())
        } else {
            Err(stderr)
        }
    }
}

/// Register the `macros` CLI command on the user's `PATH`.
pub fn install_cli() -> Result<InstallOutcome, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("cannot locate macros executable: {e}"))?;
    let exe = resolve_cli_executable(&current_exe);

    #[cfg(target_os = "macos")]
    {
        let link_path = PathBuf::from("/usr/local/bin/macros");
        let mut outcome = match install_symlink_at(&exe, &link_path) {
            Ok(outcome) => outcome,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let shell_cmd = format!(
                    "mkdir -p /usr/local/bin && ln -sfn {} {}",
                    shell_single_quote(&exe.to_string_lossy()),
                    shell_single_quote(&link_path.to_string_lossy()),
                );
                run_macos_admin_shell(&shell_cmd).map_err(|err| {
                    format!(
                        "Could not install {}: {err}. You can run manually: sudo ln -sf {} {}",
                        link_path.display(),
                        shell_single_quote(&exe.to_string_lossy()),
                        link_path.display()
                    )
                })?;
                InstallOutcome::Installed {
                    path: link_path.clone(),
                    target: exe,
                    note: None,
                }
            }
            Err(e) => return Err(format!("failed to install {}: {e}", link_path.display())),
        };
        if let InstallOutcome::Installed { ref mut note, .. } = outcome {
            let path_env = std::env::var("PATH").unwrap_or_default();
            if !dir_in_path(Path::new("/usr/local/bin"), &path_env) {
                *note = Some(
                    "add /usr/local/bin to your PATH to run 'macros' from any shell".to_string(),
                );
            }
        }
        Ok(outcome)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let system_bin = PathBuf::from("/usr/bin/macros");
        if system_bin.exists() && resolve_cli_executable(&system_bin) == exe {
            return Ok(InstallOutcome::AlreadyInstalled { path: system_bin });
        }
        let home = crate::runtime::home_dir()
            .ok_or_else(|| "cannot determine home directory".to_string())?;
        let bin_dir = home.join(".local").join("bin");
        let link_path = bin_dir.join("macros");
        let mut outcome = install_symlink_at(&exe, &link_path)
            .map_err(|e| format!("failed to install {}: {e}", link_path.display()))?;
        if let InstallOutcome::Installed { ref mut note, .. } = outcome {
            let path_env = std::env::var("PATH").unwrap_or_default();
            if !dir_in_path(&bin_dir, &path_env) {
                *note = Some(format!(
                    "add {} to your PATH to run 'macros' from any shell",
                    bin_dir.display()
                ));
            }
        }
        Ok(outcome)
    }

    #[cfg(target_os = "windows")]
    {
        install_cli_windows(&exe)
    }
}

/// Remove a previously installed `macros` CLI command from `PATH`.
pub fn uninstall_cli() -> Result<InstallOutcome, String> {
    #[cfg(target_os = "macos")]
    {
        let link_path = PathBuf::from("/usr/local/bin/macros");
        match uninstall_symlink_at(&link_path) {
            Ok(outcome) => Ok(outcome),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let shell_cmd =
                    format!("rm -f {}", shell_single_quote(&link_path.to_string_lossy()));
                run_macos_admin_shell(&shell_cmd)
                    .map_err(|err| format!("Could not remove {}: {err}", link_path.display()))?;
                Ok(InstallOutcome::Removed { path: link_path })
            }
            Err(e) => Err(format!("failed to remove {}: {e}", link_path.display())),
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = crate::runtime::home_dir()
            .ok_or_else(|| "cannot determine home directory".to_string())?;
        let link_path = home.join(".local").join("bin").join("macros");
        uninstall_symlink_at(&link_path)
            .map_err(|e| format!("failed to remove {}: {e}", link_path.display()))
    }

    #[cfg(target_os = "windows")]
    {
        let current_exe =
            std::env::current_exe().map_err(|e| format!("cannot locate macros executable: {e}"))?;
        let exe = resolve_cli_executable(&current_exe);
        uninstall_cli_windows(&exe)
    }
}

#[cfg(target_os = "windows")]
fn install_cli_windows(exe: &Path) -> Result<InstallOutcome, String> {
    use crate::util::HideConsole as _;

    let dir = exe
        .parent()
        .ok_or_else(|| "cannot determine macros install directory".to_string())?;
    let current_path = std::env::var("PATH").unwrap_or_default();
    if dir_in_path(dir, &current_path) {
        return Ok(InstallOutcome::AlreadyInstalled {
            path: exe.to_path_buf(),
        });
    }
    let dir_str = dir.to_string_lossy().replace('\'', "''");
    let ps = format!(
        "$d = '{dir_str}'; \
         $p = [Environment]::GetEnvironmentVariable('Path', 'User'); \
         $parts = @(); if ($p) {{ $parts = $p -split ';' | Where-Object {{ $_ -ne '' }} }}; \
         if ($parts | Where-Object {{ $_.TrimEnd('\\','/') -ieq $d.TrimEnd('\\','/') }}) {{ exit 0 }}; \
         $newPath = ($parts + $d) -join ';'; \
         [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')"
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .hide_console()
        .output()
        .map_err(|e| format!("failed to run powershell: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("failed to update user PATH: {stderr}"));
    }
    Ok(InstallOutcome::Installed {
        path: exe.to_path_buf(),
        target: dir.to_path_buf(),
        note: Some("restart open terminals to pick up the updated PATH".to_string()),
    })
}

#[cfg(target_os = "windows")]
fn uninstall_cli_windows(exe: &Path) -> Result<InstallOutcome, String> {
    use crate::util::HideConsole as _;

    let dir = exe
        .parent()
        .ok_or_else(|| "cannot determine macros install directory".to_string())?;
    let dir_str = dir.to_string_lossy().replace('\'', "''");
    let ps = format!(
        "$d = '{dir_str}'; \
         $p = [Environment]::GetEnvironmentVariable('Path', 'User'); \
         if (-not $p) {{ exit 3 }}; \
         $parts = $p -split ';' | Where-Object {{ $_ -ne '' }}; \
         $kept = $parts | Where-Object {{ $_.TrimEnd('\\','/') -ine $d.TrimEnd('\\','/') }}; \
         if ($kept.Count -eq $parts.Count) {{ exit 3 }}; \
         [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')"
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .hide_console()
        .output()
        .map_err(|e| format!("failed to run powershell: {e}"))?;
    if out.status.code() == Some(3) {
        return Ok(InstallOutcome::NotInstalled {
            path: exe.to_path_buf(),
        });
    }
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("failed to update user PATH: {stderr}"));
    }
    Ok(InstallOutcome::Removed {
        path: exe.to_path_buf(),
    })
}

/// Result of the launch-time CLI registration check (macOS `.app` bundles).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum StartupCliAction {
    /// Nothing to do: already installed, non-bundled dev build, non-macOS,
    /// occupied by an unrelated binary, or the user was already prompted once.
    Done,
    /// Silently installed or updated `/usr/local/bin/macros` without needing
    /// administrator privileges.
    AutoInstalled(InstallOutcome),
    /// `/usr/local/bin/macros` needs administrator privileges and the user has
    /// not yet been asked; show a one-time prompt.
    PromptForInstall,
}

/// True when `exe` lives inside a macOS `.app` bundle
/// (`.../Something.app/Contents/MacOS/...`). Returns `false` for dev builds
/// (`target/debug/macros`) so startup checks never touch `/usr/local/bin`
/// during development or tests.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_bundled_macos_app(exe: &Path) -> bool {
    let mut cur = exe.parent();
    // Expect `.../Foo.app/Contents/MacOS`
    let Some(macos_dir) = cur else {
        return false;
    };
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return false;
    }
    cur = macos_dir.parent();
    let Some(contents_dir) = cur else {
        return false;
    };
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return false;
    }
    contents_dir
        .parent()
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        == Some("app")
}

#[cfg(target_os = "macos")]
fn startup_prompt_marker_path() -> PathBuf {
    crate::runtime::config_directory().join("cli-install-prompted")
}

/// Persist the one-time prompt marker at `marker_path` so startup never nags
/// the user more than once.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn mark_startup_cli_prompted_at(marker_path: &Path) {
    if let Some(parent) = marker_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(marker_path, b"1\n");
}

/// Record that the user has already been offered the one-time CLI install
/// prompt on this machine.
pub fn mark_startup_cli_prompted() {
    #[cfg(target_os = "macos")]
    mark_startup_cli_prompted_at(&startup_prompt_marker_path());
}

/// Pure testable core of [`check_startup_cli_install`]: attempt a silent
/// non-privileged symlink install at `link_path`, falling back to
/// [`StartupCliAction::PromptForInstall`] only on `PermissionDenied` when
/// `marker_path` does not yet exist.
#[cfg(any(target_os = "macos", all(unix, test)))]
pub(crate) fn evaluate_startup_install_at(
    exe: &Path,
    link_path: &Path,
    marker_path: &Path,
) -> StartupCliAction {
    match install_symlink_at(exe, link_path) {
        Ok(InstallOutcome::AlreadyInstalled { .. }) => StartupCliAction::Done,
        Ok(outcome @ InstallOutcome::Installed { .. }) => StartupCliAction::AutoInstalled(outcome),
        Ok(_) => StartupCliAction::Done,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if marker_path.exists() {
                StartupCliAction::Done
            } else {
                StartupCliAction::PromptForInstall
            }
        }
        Err(_) => StartupCliAction::Done,
    }
}

/// Launch-time CLI registration check.
///
/// - On macOS `.app` bundles: silently links `/usr/local/bin/macros` when
///   `/usr/local/bin` is writable, or requests a one-time prompt when admin
///   privileges are needed.
/// - On Linux (`.deb`/`.rpm` installs to `/usr/bin/macros`), Windows (MSI adds
///   `[INSTALLDIR]` to `PATH`), and non-bundled dev builds: no-op.
pub fn check_startup_cli_install() -> StartupCliAction {
    #[cfg(target_os = "macos")]
    {
        let Ok(current_exe) = std::env::current_exe() else {
            return StartupCliAction::Done;
        };
        let exe = resolve_cli_executable(&current_exe);
        if !is_bundled_macos_app(&exe) {
            return StartupCliAction::Done;
        }
        let link_path = PathBuf::from("/usr/local/bin/macros");
        let marker = startup_prompt_marker_path();
        evaluate_startup_install_at(&exe, &link_path, &marker)
    }
    #[cfg(not(target_os = "macos"))]
    {
        StartupCliAction::Done
    }
}

/// CLI entrypoint for `macros --install-cli` / `macros --uninstall-cli`.
pub fn run_install_cli(uninstall: bool) -> i32 {
    let result = if uninstall {
        uninstall_cli()
    } else {
        install_cli()
    };
    match result {
        Ok(outcome) => {
            println!("{}", outcome.message());
            0
        }
        Err(err) => {
            eprintln!("macros: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_single_quote_and_applescript_escape_handle_special_chars() {
        assert_eq!(
            shell_single_quote("/Applications/Macros.app/Contents/MacOS/macros"),
            "'/Applications/Macros.app/Contents/MacOS/macros'"
        );
        assert_eq!(
            shell_single_quote("/tmp/it's a dir/macros"),
            "'/tmp/it'\\''s a dir/macros'"
        );
        assert_eq!(
            applescript_escape("ln -sf \"a\\b\" c"),
            "ln -sf \\\"a\\\\b\\\" c"
        );
    }

    #[test]
    fn dir_in_path_matches_normalized_entries() {
        #[cfg(unix)]
        let path_env = "/usr/local/bin:/Users/me/.local/bin/:/usr/bin";
        #[cfg(windows)]
        let path_env = r"C:\Windows\System32;C:\Program Files\Macros\;C:\Tools";

        #[cfg(unix)]
        {
            assert!(dir_in_path(Path::new("/usr/local/bin"), path_env));
            assert!(dir_in_path(Path::new("/Users/me/.local/bin"), path_env));
            assert!(!dir_in_path(Path::new("/opt/custom/bin"), path_env));
        }
        #[cfg(windows)]
        {
            assert!(dir_in_path(Path::new(r"c:\program files\macros"), path_env));
            assert!(!dir_in_path(Path::new(r"C:\Other"), path_env));
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_install_update_and_uninstall_round_trip() {
        let root = std::env::temp_dir().join(format!("macros-cli-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin_a = root.join("app-a").join("macros");
        let bin_b = root.join("app-b").join("macros");
        let link = root.join("bin").join("macros");
        std::fs::create_dir_all(bin_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(bin_b.parent().unwrap()).unwrap();
        std::fs::write(&bin_a, b"a").unwrap();
        std::fs::write(&bin_b, b"b").unwrap();

        // 1. Fresh install creates parent dir + symlink.
        let out = install_symlink_at(&bin_a, &link).unwrap();
        assert!(matches!(out, InstallOutcome::Installed { .. }), "{out:?}");
        assert_eq!(
            resolve_cli_executable(&std::fs::read_link(&link).unwrap()),
            resolve_cli_executable(&bin_a)
        );

        // 2. Re-installing same target is idempotent.
        let out = install_symlink_at(&bin_a, &link).unwrap();
        assert_eq!(out, InstallOutcome::AlreadyInstalled { path: link.clone() });

        // 3. Updating symlink to a moved app replaces the symlink.
        let out = install_symlink_at(&bin_b, &link).unwrap();
        assert!(matches!(out, InstallOutcome::Installed { .. }), "{out:?}");
        assert_eq!(
            resolve_cli_executable(&std::fs::read_link(&link).unwrap()),
            resolve_cli_executable(&bin_b)
        );

        // 4. Uninstalling removes our symlink; second uninstall reports NotInstalled.
        assert_eq!(
            uninstall_symlink_at(&link).unwrap(),
            InstallOutcome::Removed { path: link.clone() }
        );
        assert!(!link.exists());
        assert_eq!(
            uninstall_symlink_at(&link).unwrap(),
            InstallOutcome::NotInstalled { path: link.clone() }
        );

        // 5. Refuses to overwrite an unrelated regular file or remove an unrelated symlink.
        std::fs::write(&link, b"other program").unwrap();
        assert_eq!(
            install_symlink_at(&bin_a, &link).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(uninstall_symlink_at(&link).is_err());

        std::fs::remove_file(&link).unwrap();
        let other = root.join("other-tool");
        std::fs::write(&other, b"x").unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(uninstall_symlink_at(&link).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_bundled_macos_app_paths() {
        assert!(is_bundled_macos_app(Path::new(
            "/Applications/Macros.app/Contents/MacOS/macros"
        )));
        assert!(is_bundled_macos_app(Path::new(
            "/Users/me/Applications/Macros.app/Contents/MacOS/macros"
        )));
        assert!(!is_bundled_macos_app(Path::new(
            "/Users/me/repos/macros/target/debug/macros"
        )));
        assert!(!is_bundled_macos_app(Path::new("/usr/local/bin/macros")));
        assert!(!is_bundled_macos_app(Path::new(
            "/Applications/Macros.app/macros"
        )));
    }

    #[cfg(unix)]
    #[test]
    fn startup_install_auto_links_or_prompts_once_on_permission_denied() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("macros-cli-startup-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe = root.join("Macros.app/Contents/MacOS/macros");
        let bin_dir = root.join("writable-bin");
        let link = bin_dir.join("macros");
        let marker = root.join("config/cli-install-prompted");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(&exe, b"bin").unwrap();

        // 1. Writable target directory auto-installs silently.
        let action = evaluate_startup_install_at(&exe, &link, &marker);
        assert!(
            matches!(action, StartupCliAction::AutoInstalled(_)),
            "{action:?}"
        );

        // 2. Subsequent runs see it already installed and do nothing.
        assert_eq!(
            evaluate_startup_install_at(&exe, &link, &marker),
            StartupCliAction::Done
        );

        // 3. Unrelated regular file at target is left alone without prompting.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, b"unrelated").unwrap();
        assert_eq!(
            evaluate_startup_install_at(&exe, &link, &marker),
            StartupCliAction::Done
        );

        // 4. Read-only directory triggers a one-time prompt, then stays silent
        //    once the marker file is written (skipped if running as root).
        let ro_dir = root.join("readonly-bin");
        std::fs::create_dir_all(&ro_dir).unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ro_link = ro_dir.join("macros");
        let ro_probe = evaluate_startup_install_at(&exe, &ro_link, &marker);
        if ro_probe == StartupCliAction::PromptForInstall {
            mark_startup_cli_prompted_at(&marker);
            assert!(marker.is_file());
            assert_eq!(
                evaluate_startup_install_at(&exe, &ro_link, &marker),
                StartupCliAction::Done
            );
        }
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
