//! SSH process execution, multiplexing, cancellation, and status reporting.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::path::Host;
use super::script::{EXIT_IS_DIR, EXIT_NOT_FOUND, SENTINEL, login_command};
use crate::util::HideConsole;

// --- Running ssh -------------------------------------------------------------

/// The `ssh` invocation for one operation on `host` (without stdin).
pub fn ssh_command(host: &Host, remote_command: &str) -> Command {
    let mut cmd = Command::new("ssh");
    for opt in [
        // Never prompt (passwords, passphrases, unknown host keys): fail with
        // a message instead — macros has no business handling credentials.
        "BatchMode=yes",
        "ConnectTimeout=15",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ] {
        cmd.arg("-o").arg(opt);
    }
    if let Some(path) = control_path(host) {
        cmd.arg("-o").arg("ControlMaster=auto");
        cmd.arg("-o").arg(format!("ControlPath={}", path.display()));
        cmd.arg("-o").arg("ControlPersist=600");
    }
    // No pty, no escape character: stdin is a byte stream (the file to write).
    cmd.args(["-T", "-e", "none"]);
    if let Some(port) = host.port {
        cmd.arg("-p").arg(port.to_string());
    }
    if let Some(user) = &host.user {
        cmd.arg("-l").arg(user);
    }
    // `--` ends ssh's options, so no host can be read as one (parse also
    // rejects a leading `-`).
    cmd.arg("--").arg(&host.host).arg(remote_command);
    crate::process::apply_global(&mut cmd);
    cmd
}

/// The shared-connection socket for `host`: a short hashed name (Unix socket
/// paths are limited to ~104 bytes) in a private, per-user directory. `None`
/// on Windows (its OpenSSH has no ControlMaster) or when the directory can't
/// be made safe.
fn control_path(host: &Host) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::hash::{Hash, Hasher};
        let dir = control_dir()?;
        let mut h = rustc_hash::FxHasher::default();
        host.hash(&mut h);
        Some(dir.join(format!("{:016x}", h.finish())))
    }
    #[cfg(not(unix))]
    {
        let _ = host;
        None
    }
}

#[cfg(unix)]
fn control_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        // `/tmp`, not `$TMPDIR`: macOS's per-user temp dir is long enough to
        // push the socket path past the limit.
        let dir = PathBuf::from(format!("/tmp/macros-ssh-{uid}"));
        crate::util::ensure_private_dir(&dir).ok()?;
        Some(dir)
    })
    .clone()
}

/// Whether a master connection to `host` is (probably) up.
fn connected(host: &Host) -> bool {
    control_path(host).is_some_and(|p| p.exists())
}

/// The outcome of one script run.
#[derive(Debug)]
pub struct Output {
    pub code: i32,
    /// Stdout after the [`SENTINEL`] (rc-file noise before it dropped).
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub(super) static NEXT_OP: AtomicU64 = AtomicU64::new(0);

/// A running ssh, killable by `C-g`.
struct Running {
    child: Arc<Mutex<Child>>,
    cancelled: Arc<AtomicBool>,
}

fn running() -> &'static Mutex<HashMap<u64, Running>> {
    static RUNNING: OnceLock<Mutex<HashMap<u64, Running>>> = OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// Kill every remote operation in flight (`C-g`). Returns how many there were.
pub fn cancel_all() -> usize {
    let running = running().lock().unwrap_or_else(|e| e.into_inner());
    for op in running.values() {
        op.cancelled.store(true, Ordering::SeqCst);
        let _ = op.child.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
    running.len()
}

/// A "host" whose commands run through a local `/bin/sh -c` (standing in for
/// the remote login shell) instead of ssh — tests of the whole remote path
/// without a server.
#[cfg(all(test, unix))]
pub(crate) const TEST_HOST: &str = "macros-test-local";

/// The command that runs a script on `host`. Tests run it through a local
/// `/bin/sh -c`, standing in for the remote login shell.
fn transport(host: &Host, remote_command: &str) -> Command {
    #[cfg(all(test, unix))]
    if host.host == TEST_HOST {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(remote_command);
        return cmd;
    }
    ssh_command(host, remote_command)
}

/// Run `script` on `host`, feeding `data` to it on stdin after the script.
pub fn exec(host: &Host, script: &str, data: &[u8]) -> io::Result<Output> {
    if !connected(host) {
        announce(host);
    }
    let mut cmd = transport(host, &login_command(script.len()));
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .hide_console();
    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                io::ErrorKind::NotFound,
                "ssh not found — install OpenSSH to edit remote files",
            )
        } else {
            err
        }
    })?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let child = Arc::new(Mutex::new(child));
    let cancelled = Arc::new(AtomicBool::new(false));
    let id = NEXT_OP.fetch_add(1, Ordering::Relaxed);
    running().lock().unwrap_or_else(|e| e.into_inner()).insert(
        id,
        Running {
            child: child.clone(),
            cancelled: cancelled.clone(),
        },
    );
    let mut input = Vec::with_capacity(script.len() + data.len());
    input.extend_from_slice(script.as_bytes());
    input.extend_from_slice(data);
    // A script that exits early (a refused write) closes its stdin: the
    // broken pipe is expected, not an error.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let mut out = Vec::new();
    let read = stdout.read_to_end(&mut out);
    let err = err_reader.join().unwrap_or_default();
    let _ = writer.join();
    let status = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
    running()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    if cancelled.load(Ordering::SeqCst) {
        settle(host, false);
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    read?;
    let code = status?.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&err).trim().to_string();
    if code == 255 {
        settle(host, false);
        return Err(ssh_failure(host, &stderr));
    }
    settle(host, true);
    let stdout = match find(&out, SENTINEL) {
        Some(at) => out.split_off(at + SENTINEL.len()),
        None => Vec::new(),
    };
    Ok(Output {
        code,
        stdout,
        stderr,
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// An ssh-level failure (exit 255), with the fix spelled out for the common
/// cases.
pub(super) fn ssh_failure(host: &Host, stderr: &str) -> io::Error {
    let name = host.spec();
    let lower = stderr.to_ascii_lowercase();
    let message = if lower.contains("permission denied") || lower.contains("passphrase") {
        format!(
            "ssh {name}: authentication needs a password or passphrase, which macros never asks \
             for — add a key to ssh-agent (ssh-add) or ~/.ssh/config, then retry"
        )
    } else if lower.contains("host key verification failed") {
        format!(
            "ssh {name}: the host key is unknown or changed — run `{}` once in a terminal \
             to verify it, then retry",
            host.ssh_invocation()
        )
    } else if stderr.is_empty() {
        format!("ssh {name}: connection failed")
    } else {
        format!(
            "ssh {name}: {}",
            stderr.lines().last().unwrap_or(stderr).trim()
        )
    };
    io::Error::new(io::ErrorKind::ConnectionRefused, message)
}

/// The error a script's non-zero exit stands for.
pub(super) fn script_error(out: &Output, what: &str) -> io::Error {
    let kind = match out.code {
        EXIT_NOT_FOUND => io::ErrorKind::NotFound,
        EXIT_IS_DIR => io::ErrorKind::IsADirectory,
        _ => io::ErrorKind::Other,
    };
    let detail = match out.code {
        EXIT_NOT_FOUND => "No such file or directory".to_string(),
        EXIT_IS_DIR => "Is a directory".to_string(),
        _ if out.stderr.is_empty() => format!("failed (exit {})", out.code),
        _ => out.stderr.lines().last().unwrap_or_default().to_string(),
    };
    io::Error::new(kind, format!("{what}: {detail}"))
}

// --- Status --------------------------------------------------------------------

type Subscribers = Vec<futures::channel::mpsc::UnboundedSender<String>>;

fn subscribers() -> &'static Mutex<Subscribers> {
    static SUBS: OnceLock<Mutex<Subscribers>> = OnceLock::new();
    SUBS.get_or_init(Default::default)
}

/// Status lines for the echo area ("Connecting to host…", failures of
/// background listings). Each editor window subscribes once.
pub fn subscribe() -> futures::channel::mpsc::UnboundedReceiver<String> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    subscribers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(tx);
    rx
}

/// Publish `message` to every subscribed window.
pub fn report(message: impl Into<String>) {
    let message = message.into();
    subscribers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|tx| tx.unbounded_send(message.clone()).is_ok());
}

/// Hosts a "Connecting…" was shown for: when, and whether the attempt has
/// since finished.
fn connecting() -> &'static Mutex<HashMap<Host, (Instant, bool)>> {
    static CONNECTING: OnceLock<Mutex<HashMap<Host, (Instant, bool)>>> = OnceLock::new();
    CONNECTING.get_or_init(Default::default)
}

fn announce(host: &Host) {
    let mut connecting = connecting().lock().unwrap_or_else(|e| e.into_inner());
    // Without a control socket (Windows) every operation reconnects; say so
    // once a minute, not on every keystroke of a completion.
    let fresh = connecting
        .get(host)
        .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(60));
    if fresh {
        connecting.insert(host.clone(), (Instant::now(), false));
        report(format!("Connecting to {}… (C-g to cancel)", host.spec()));
    }
}

/// An operation on `host` finished (`ok`: the connection worked). Follows up
/// a "Connecting…" once; a failure forgets it, so a retry announces again.
pub(super) fn settle(host: &Host, ok: bool) {
    let mut connecting = connecting().lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, done)) = connecting.get_mut(host) else {
        return;
    };
    if !*done && ok {
        report(format!("Connected to {}", host.spec()));
    }
    *done = true;
    if !ok || connected(host) {
        connecting.remove(host);
    }
}

/// Run `work` on a fresh thread (network waits must not tie up a shared
/// executor's workers) and await its result.
pub fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl std::future::Future<Output = Option<T>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    async move { rx.await.ok() }
}
