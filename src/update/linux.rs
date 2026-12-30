//! Package-manager install. dpkg and rpm replace `/usr/bin/macros` by
//! rename, so the running process keeps its (now unlinked) binary and the
//! new one takes effect on relaunch. Installing needs root: `pkexec` asks
//! through the desktop's polkit agent.

use std::path::Path;
use std::process::{Command, Stdio};

use super::download;

/// Where our `.deb` / `.rpm` installs the binary (see `nfpm.yaml`).
const INSTALLED_BIN: &str = "/usr/bin/macros";
/// The package name in `nfpm.yaml`.
const PACKAGE_NAME: &str = "macros";

/// Ed25519 public key (64 hex chars) that the `.sig` sidecar of a Linux
/// update artifact must verify against — the release pipeline embeds it via
/// `MACROS_RELEASE_SIGNING_PUBKEY` (compare `cargo:rustc-env`). When unset
/// (local builds, and releases before signing was introduced), the Linux
/// self-update keeps its historical same-origin SHA-256 verification only;
/// the macOS and Windows arms pin Team ID / Authenticode independently.
const RELEASE_PUBKEY_HEX: Option<&str> = option_env!("MACROS_RELEASE_SIGNING_PUBKEY");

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

/// Verify `sig` (64 ed25519 bytes) over `artifact` with `pubkey`. Pure, so
/// tests can exercise the crypto path without network or an embedded key.
fn verify_signature(pubkey: &[u8], artifact: &[u8], sig: &[u8]) -> Result<(), String> {
    use ring::signature::{ED25519, UnparsedPublicKey};

    UnparsedPublicKey::new(&ED25519, pubkey)
        .verify(artifact, sig)
        .map_err(|_| {
            "the update package's signature is missing or invalid — refusing to \
             install it; install the new version from the downloads page instead"
                .to_string()
        })
}

/// Verify the ed25519 signature of the downloaded package against the
/// embedded release key before anything runs as root. A same-origin SHA-256
/// sidecar (see `download::fetch_sha256`) doesn't help when the update origin
/// itself is compromised, so the artifact must additionally be signed by the
/// release key; the `.sig` sidecar can sit on the compromised origin freely —
/// it's worthless without the private key. No-op while no key is embedded.
pub fn verify_artifact_signature(url: &str, file: &Path) -> Result<(), String> {
    let Some(hex) = RELEASE_PUBKEY_HEX else {
        // Fail-loud, not fail-open: a release build without an embedded key
        // silently downgrades to checksum-only verification, indistinguishable
        // from a legacy release. Make the downgrade visible at runtime so a
        // pipeline regression (missing/renamed env var) is noticeable.
        if cfg!(not(debug_assertions)) {
            eprintln!(
                "warning: this release build has no MACROS_RELEASE_SIGNING_PUBKEY — \
                 Linux self-update falls back to checksum-only verification"
            );
        }
        return Ok(());
    };
    let key: [u8; 32] = crate::util::hex_decode(hex.trim())
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| {
            "MACROS_RELEASE_SIGNING_PUBKEY is not 64 hex chars — release build \
             misconfiguration; refusing to self-update"
                .to_string()
        })?;
    let sig = download::fetch_signature(url)?;
    let artifact = std::fs::read(file).map_err(|e| format!("reading downloaded package: {e}"))?;
    verify_signature(&key, &artifact, &sig).inspect_err(|_msg| {
        let _ = std::fs::remove_file(file);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_is_a_noop_until_a_release_key_is_embedded() {
        if RELEASE_PUBKEY_HEX.is_some() {
            // A signing key was baked into this build (release CI); the
            // no-op path doesn't apply and there's nothing to assert here.
            return;
        }
        // Without an embedded key the Linux arm keeps its historical
        // checksum-only behavior, exactly like pre-signing releases.
        let artifact = std::env::temp_dir().join(format!("macros-sig-test-{}", std::process::id()));
        std::fs::write(&artifact, b"not really a package").unwrap();
        let res = verify_artifact_signature("https://macros.dev/fake.deb", &artifact);
        let _ = std::fs::remove_file(&artifact);
        assert!(res.is_ok());
    }

    #[test]
    fn signature_verification_rejects_tampered_or_foreign_artifacts() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};

        let rng = SystemRandom::new();
        let key_pair =
            Ed25519KeyPair::from_pkcs8(Ed25519KeyPair::generate_pkcs8(&rng).unwrap().as_ref())
                .unwrap();
        let pubkey = key_pair.public_key().as_ref();
        let artifact = b"macros .deb bytes";
        let good_sig = key_pair.sign(artifact);

        // The genuine signature over the genuine artifact verifies.
        assert!(verify_signature(pubkey, artifact, good_sig.as_ref()).is_ok());
        // One flipped byte in the artifact breaks it.
        assert!(verify_signature(pubkey, b"macros .deb bytEz", good_sig.as_ref()).is_err());
        // A different keypair rejects the signature...
        let other =
            Ed25519KeyPair::from_pkcs8(Ed25519KeyPair::generate_pkcs8(&rng).unwrap().as_ref())
                .unwrap();
        assert!(
            verify_signature(other.public_key().as_ref(), artifact, good_sig.as_ref()).is_err()
        );
        // ...and so does a truncated or empty signature.
        assert!(verify_signature(pubkey, artifact, &good_sig.as_ref()[..63]).is_err());
        assert!(verify_signature(pubkey, artifact, &[]).is_err());
    }
}
