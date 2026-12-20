//! Package-manager install. dpkg and rpm replace `/usr/bin/macros` by
//! rename, so the running process keeps its (now unlinked) binary and the
//! new one takes effect on relaunch. Installing needs root: `pkexec` asks
//! through the desktop's polkit agent.

use std::path::Path;
use std::process::{Command, Stdio};

/// Where our `.deb` / `.rpm` installs the binary (see `nfpm.yaml`).
const INSTALLED_BIN: &str = "/usr/bin/macros";
/// The package name in `nfpm.yaml`.
const PACKAGE_NAME: &str = "macros";

#[derive(Clone, Copy)]
pub enum Package {
    Deb,
    Rpm,
}

impl Package {
    /// The artifact extension, also the manifest key suffix
    /// (`linux-x86_64-deb`).
    pub fn ext(self) -> &'static str {
        match self {
            Package::Deb => "deb",
            Package::Rpm => "rpm",
        }
    }
}

/// The package format that installed the running binary, when it is our
/// own package's `/usr/bin/macros`. `None` for a cargo build, a tarball,
/// or a binary owned by some other package.
pub fn installed_package() -> Option<Package> {
    let exe = std::env::current_exe().ok()?;
    if exe != Path::new(INSTALLED_BIN) {
        return None;
    }
    let query = |prog: &str, args: &[&str]| {
        Command::new(prog)
            .args(args)
            .arg(INSTALLED_BIN)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    if query("dpkg-query", &["-S"]).is_some_and(|o| dpkg_owner_is_ours(&o)) {
        Some(Package::Deb)
    } else if query("rpm", &["-qf", "--queryformat", "%{NAME}"])
        .is_some_and(|o| o.trim() == PACKAGE_NAME)
    {
        Some(Package::Rpm)
    } else {
        None
    }
}

/// `dpkg-query -S` prints `<pkg>[:<arch>][, <pkg>…]: <path>` per match.
pub(super) fn dpkg_owner_is_ours(output: &str) -> bool {
    output.lines().any(|line| {
        line.rsplit_once(": ").is_some_and(|(owners, _)| {
            owners
                .split(", ")
                .any(|o| o.split(':').next() == Some(PACKAGE_NAME))
        })
    })
}

/// Install the verified package at `file` as root. apt-get (when present)
/// resolves any new dependencies; plain `dpkg -i` / `rpm -U` otherwise.
pub fn install_package(kind: Package, file: &Path) -> Result<(), String> {
    let pkexec = Path::new("/usr/bin/pkexec");
    if !pkexec.exists() {
        return Err("installing the update needs pkexec (polkit), which isn't \
             installed — install the package from the downloads page instead"
            .to_string());
    }
    let mut cmd = Command::new(pkexec);
    match kind {
        Package::Deb if Path::new("/usr/bin/apt-get").exists() => {
            cmd.args(["/usr/bin/apt-get", "install", "-y"])
        }
        Package::Deb => cmd.args(["/usr/bin/dpkg", "-i"]),
        Package::Rpm => cmd.args(["/usr/bin/rpm", "-U"]),
    };
    let out = cmd
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("pkexec: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(()),
        // pkexec's own codes: the auth dialog was dismissed or denied.
        Some(126 | 127) => {
            Err("authorization was cancelled — the update wasn't installed".to_string())
        }
        _ => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let reason = stderr.lines().rev().find(|l| !l.trim().is_empty());
            Err(format!(
                "installing the update failed: {}",
                reason.unwrap_or("unknown error").trim()
            ))
        }
    }
}

/// Spawn a detached helper that waits for *this* process to exit, then
/// execs the (now updated) installed binary. Its own process group keeps a
/// Ctrl-C in the launching terminal from killing it.
pub fn relaunch() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let pid = std::process::id();
    let script = format!("while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; exec \"$1\"");
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(INSTALLED_BIN)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("spawning relaunch helper: {e}"))
}
