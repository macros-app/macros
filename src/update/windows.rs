//! Staged MSI install. Windows won't overwrite a running exe, so the
//! verified installer runs from a detached helper once this process has
//! exited. The MSI is per-machine, so it raises one UAC prompt; it runs
//! `/passive` (a progress bar, no dialogs). A declined prompt or a failed
//! install just re-opens the old build — the next check offers it again.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use crate::util::HideConsole;

/// The verified installer [`super::install`] staged for [`relaunch`].
static STAGED_MSI: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Windows PowerShell 5.1, by absolute path so `PATH` can't substitute it.
/// It ships with every supported Windows and has `Get-AuthenticodeSignature`.
fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// Prints the signer's subject when `$env:MACROS_SIG_PATH` carries a valid
/// Authenticode signature chaining to a trusted root; exits 1 otherwise.
const SIGNER_SCRIPT: &str = "$s = Get-AuthenticodeSignature -LiteralPath $env:MACROS_SIG_PATH; \
     if ($s.Status -ne 'Valid' -or -not $s.SignerCertificate) { exit 1 }; \
     $s.SignerCertificate.Subject";

/// The certificate subject `path` is validly signed with, or `None` when
/// it is unsigned, its signature doesn't verify, or PowerShell fails. The
/// subject (not the thumbprint) is the stable identity: Trusted Signing
/// issues short-lived certificates, so the thumbprint changes per release.
pub fn authenticode_signer(path: &Path) -> Option<String> {
    let out = Command::new(powershell())
        .args(["-NoProfile", "-NonInteractive", "-Command", SIGNER_SCRIPT])
        // The path travels in the environment, never the script text, so
        // it needs no PowerShell quoting.
        .env("MACROS_SIG_PATH", path)
        .hide_console()
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let subject = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!subject.is_empty()).then_some(subject)
}

/// Remember the verified `msi` for [`relaunch`] to install.
pub fn stage(msi: PathBuf) {
    if let Ok(mut staged) = STAGED_MSI.lock() {
        *staged = Some(msi);
    }
}

/// Wait for `$env:MACROS_UPDATE_PID` to exit, run the staged installer (if
/// any) elevated into the running exe's directory, then re-open the exe.
/// Paths with spaces are quoted for msiexec; Windows paths can't contain
/// `"`, so that quoting can't be broken out of.
const APPLY_SCRIPT: &str = r#"
Wait-Process -Id ([int]$env:MACROS_UPDATE_PID) -ErrorAction SilentlyContinue
if ($env:MACROS_UPDATE_MSI) {
  $a = @('/i', ('"{0}"' -f $env:MACROS_UPDATE_MSI), '/passive', '/norestart',
     ('INSTALLDIR="{0}"' -f $env:MACROS_UPDATE_DIR.TrimEnd('\')),
     '/l*v', ('"{0}"' -f $env:MACROS_UPDATE_LOG))
  try {
Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\msiexec.exe') `
  -ArgumentList $a -Verb RunAs -Wait
  } catch {}
  Remove-Item -LiteralPath $env:MACROS_UPDATE_MSI -ErrorAction SilentlyContinue
}
Start-Process -FilePath $env:MACROS_UPDATE_EXE
"#;

/// Spawn the detached helper running [`APPLY_SCRIPT`]. It outlives us:
/// Windows doesn't kill a child when its parent exits.
pub fn relaunch() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut cmd = Command::new(powershell());
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", APPLY_SCRIPT])
        .env("MACROS_UPDATE_PID", std::process::id().to_string())
        .env("MACROS_UPDATE_EXE", &exe);
    let staged = STAGED_MSI.lock().ok().and_then(|s| s.clone());
    if let Some(msi) = staged {
        // Install over the current location, so a custom install dir
        // survives the upgrade and the relaunch finds the new exe.
        let dir = exe.parent().ok_or("the running exe has no directory")?;
        cmd.env("MACROS_UPDATE_MSI", &msi)
            .env("MACROS_UPDATE_DIR", dir)
            .env("MACROS_UPDATE_LOG", msi.with_extension("log"));
    }
    cmd.hide_console()
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("spawning the update helper: {e}"))
}
