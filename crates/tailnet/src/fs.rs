//! Security-hardened filesystem and crypto helpers (constant-time equality,
//! CSPRNG hex, atomic `0600` private writes).

use std::io::Write as _;
use std::path::Path;

use serde::Serialize;

/// Constant-time byte comparison for bearer tokens, MACs, and digests.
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
    Ok(crate::hex::encode(buf))
}

/// Atomically write sensitive bytes (`identity.json`, TLS private keys, ACME
/// account keys) to `path` with mode `0600` from creation (zero `0644 -> 0600`
/// TOCTOU window) and a randomized temp filename in `path`'s directory
/// (setting parent directory permissions to `0700` on Unix).
pub fn write_bytes_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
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
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tailnet");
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

/// Atomically serialize and write `value` as pretty JSON with mode `0600`.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let body = serde_json::to_string_pretty(value).map_err(|e| format!("serialize json: {e}"))?;
    write_bytes_atomic_private(path, format!("{body}\n").as_bytes())
}
