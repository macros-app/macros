//! Edit-server transport (Unix domain socket + loopback TCP with token auth).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── Transport ───────────────────────────────────────────────────────────────

/// How the server is reached. [`Transport::native`] picks the platform's; both
/// compile everywhere so the TCP path is tested on Unix CI too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// A Unix socket at the server path.
    #[cfg(unix)]
    Unix,
    /// 127.0.0.1 + a token, both written to the server path. Only Windows
    /// uses it outside tests.
    #[cfg_attr(unix, allow(dead_code))]
    Tcp,
}

impl Transport {
    pub fn native() -> Transport {
        #[cfg(unix)]
        return Transport::Unix;
        #[cfg(not(unix))]
        return Transport::Tcp;
    }
}

/// The per-user server path: the socket (Unix) or the address + token file
/// (Windows).
pub fn default_path() -> PathBuf {
    #[cfg(unix)]
    {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty());
        let dir = match runtime {
            Some(dir) => PathBuf::from(dir).join("macros"),
            // SAFETY: getuid has no preconditions and cannot fail.
            None => std::env::temp_dir().join(format!("macros-{}", unsafe { libc::getuid() })),
        };
        dir.join("server")
    }
    #[cfg(not(unix))]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("macros").join("server")
    }
}

/// A byte stream to or from a client.
pub(super) trait Stream: Read + Write + Send {
    fn try_clone_box(&self) -> std::io::Result<Box<dyn Stream>>;
    fn set_timeouts(&self, read: Option<Duration>, write: Option<Duration>);
}

impl Stream for TcpStream {
    fn try_clone_box(&self) -> std::io::Result<Box<dyn Stream>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn set_timeouts(&self, read: Option<Duration>, write: Option<Duration>) {
        let _ = self.set_read_timeout(read);
        let _ = self.set_write_timeout(write);
    }
}

#[cfg(unix)]
impl Stream for std::os::unix::net::UnixStream {
    fn try_clone_box(&self) -> std::io::Result<Box<dyn Stream>> {
        Ok(Box::new(self.try_clone()?))
    }
    fn set_timeouts(&self, read: Option<Duration>, write: Option<Duration>) {
        let _ = self.set_read_timeout(read);
        let _ = self.set_write_timeout(write);
    }
}

pub(super) enum Listener {
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixListener),
    Tcp(TcpListener),
}

impl Listener {
    pub(super) fn accept(&self) -> std::io::Result<Box<dyn Stream>> {
        match self {
            #[cfg(unix)]
            Listener::Unix(l) => Ok(Box::new(l.accept()?.0)),
            Listener::Tcp(l) => Ok(Box::new(l.accept()?.0)),
        }
    }
}

/// The error a bind returns when a live server already owns the path.
fn in_use(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        format!("another Macros is serving {}", path.display()),
    )
}

/// Create the server's directory, private to the user (Unix: 0700, and it
/// must be ours — a directory someone else made in a shared /tmp is refused).
fn prepare_dir(path: &Path) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    crate::util::ensure_private_dir(dir)
}

#[cfg(unix)]
pub(super) fn bind_unix(path: &Path) -> std::io::Result<Listener> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::{UnixListener, UnixStream};
    prepare_dir(path)?;
    let listener = match UnixListener::bind(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                return Err(in_use(path));
            }
            // Left behind by a Macros that exited: take it over.
            std::fs::remove_file(path)?;
            UnixListener::bind(path)?
        }
        other => other?,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Listener::Unix(listener))
}

/// The TCP server file's contents: `ADDRESS TOKEN`.
pub(super) fn read_tcp_file(path: &Path) -> std::io::Result<(String, String)> {
    let text = std::fs::read_to_string(path)?;
    let mut parts = text.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(addr), Some(token)) => Ok((addr.to_string(), token.to_string())),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is malformed", path.display()),
        )),
    }
}

pub(super) fn bind_tcp(path: &Path) -> std::io::Result<(Listener, String)> {
    prepare_dir(path)?;
    if let Ok((addr, _)) = read_tcp_file(path)
        && TcpStream::connect_timeout(
            &addr.parse().map_err(std::io::Error::other)?,
            Duration::from_millis(300),
        )
        .is_ok()
    {
        return Err(in_use(path));
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    let token = crate::util::hex_encode(bytes);
    let contents = format!("{} {token}\n", listener.local_addr()?);
    write_private(path, &contents)?;
    Ok((Listener::Tcp(listener), token))
}

/// Write `contents` to `path`, readable by its owner only on Unix (elsewhere
/// the per-user app-data directory's ACLs apply).
fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(contents.as_bytes())
}

pub(super) use crate::util::constant_time_eq as token_matches;
