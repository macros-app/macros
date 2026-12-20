//! Blocking TCP/TLS/UDP socket transport, handle tables, and TLS setup: the
//! process-wide handle tables behind the ids handed to Scheme, the shared
//! last-error slot, TLS setup, and the hand-rolled DNS resolver. No Steel
//! coupling: the registrations call into this.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

// --- handle tables -----------------------------------------------------------
// Process-wide tables of open connections/listeners/sockets/databases, keyed by
// the ids handed to Scheme. Connections are buffered so `*-recv-line` and
// exact-length `*-recv-bytes` reads compose (an IMAP literal follows its
// control line in the same buffer). Only the engine thread calls the blocking
// primitives, but the Mutexes also let the async socket worker threads (editor
// side) share the same error slot and id source. Contention is nil in practice.

static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Next connection/listener/socket/database id (shared across every handle
/// kind so an id is globally unambiguous).
pub(crate) fn sock_next_id() -> usize {
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A process-wide table of open handles of one kind, keyed by the ids
/// [`sock_next_id`] hands out.
pub(crate) struct Handles<T>(LazyLock<Mutex<HashMap<usize, T>>>);

impl<T> Handles<T> {
    pub(crate) const fn new() -> Self {
        Handles(LazyLock::new(|| Mutex::new(HashMap::new())))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, HashMap<usize, T>> {
        self.0.lock().unwrap()
    }

    /// Store `handle` under a fresh id and return the id.
    pub(crate) fn insert(&self, handle: T) -> usize {
        let id = sock_next_id();
        self.lock().insert(id, handle);
        id
    }

    /// Drop handle `id`; whether it existed.
    pub(crate) fn remove(&self, id: usize) -> bool {
        self.lock().remove(&id).is_some()
    }
}

/// An open client connection: the buffered stream, plus any bytes a
/// `recv-line`/`recv-bytes` already pulled off it before a read timeout (or
/// other error) cut it short. Those are handed back first on the next receive,
/// so a timeout mid-line never loses data.
pub(crate) struct Conn {
    pub(crate) reader: std::io::BufReader<Sock>,
    pub(crate) pending: Vec<u8>,
}

impl Conn {
    pub(crate) fn new(sock: Sock) -> Self {
        Conn {
            reader: std::io::BufReader::new(sock),
            pending: Vec::new(),
        }
    }
}

pub(crate) static CONNS: Handles<Conn> = Handles::new();
pub(crate) static LISTENERS: Handles<std::net::TcpListener> = Handles::new();
pub(crate) static UDP: Handles<std::net::UdpSocket> = Handles::new();

// --- the shared last-error slot ----------------------------------------------

/// The most recent failure of any socket, UDP, SQLite or DNS primitive (and of
/// the async socket workers), for `(socket-last-error)` / `(sqlite-last-error)`.
fn last_error_slot() -> &'static Mutex<String> {
    static ERR: OnceLock<Mutex<String>> = OnceLock::new();
    ERR.get_or_init(|| Mutex::new(String::new()))
}

/// The last recorded failure (see [`set_last_error`]).
pub(crate) fn last_error() -> String {
    last_error_slot().lock().unwrap().clone()
}

/// Record `msg` as the last failure.
pub(crate) fn set_last_error(msg: String) {
    *last_error_slot().lock().unwrap() = msg;
}

/// `r`'s value, or `fallback` after recording its error as the last failure —
/// the "0 / #f / \"\" on failure, details in `*-last-error`" convention.
pub(crate) fn or_report<T>(r: Result<T, String>, fallback: T) -> T {
    r.unwrap_or_else(|e| {
        set_last_error(e);
        fallback
    })
}

// --- streams and TLS -----------------------------------------------------------

/// A byte stream that is either plain TCP or TLS-over-TCP. `Read`/`Write`
/// delegate to the inner stream; `tls-upgrade` swaps a `Plain` for a `Tls` in
/// place (STARTTLS). Boxed TLS variant keeps the enum small.
pub(crate) enum Sock {
    Plain(std::net::TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>),
}

impl Sock {
    /// The underlying TCP stream, for timeout/shutdown control.
    pub(crate) fn tcp(&self) -> &std::net::TcpStream {
        match self {
            Sock::Plain(t) => t,
            Sock::Tls(s) => s.get_ref(),
        }
    }
}

impl std::io::Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Sock::Plain(t) => t.read(buf),
            Sock::Tls(s) => s.read(buf),
        }
    }
}

impl std::io::Write for Sock {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Sock::Plain(t) => t.write(buf),
            Sock::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Sock::Plain(t) => t.flush(),
            Sock::Tls(s) => s.flush(),
        }
    }
}

/// Bytes as the byte-preserving latin-1 string the socket primitives return.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// A rustls client config trusting the platform certificate store. Shared by
/// `tls-connect`, `tls-upgrade`, and the async/WebSocket socket workers. The
/// store is loaded once and cached; if it came back empty (loading failed),
/// nothing is cached and the next connection tries again.
pub(crate) fn tls_client_config() -> Arc<rustls::ClientConfig> {
    static CACHED: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(config) = CACHED.get() {
        return config.clone();
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    let loaded = !roots.is_empty();
    let config = Arc::new(
        rustls::ClientConfig::builder_with_provider(super::crypto_provider())
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    if loaded {
        let _ = CACHED.set(config.clone());
    }
    config
}

/// Open a plain TCP connection with the given timeouts (0 = a sane default).
pub(crate) fn tcp_connect_impl(
    host: &str,
    port: u16,
    connect_ms: u64,
    read_ms: u64,
) -> Result<std::net::TcpStream, String> {
    use std::net::ToSocketAddrs;
    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}: {e}"))?
        .next()
        .ok_or_else(|| format!("resolve {host}: no addresses"))?;
    let connect_ms = if connect_ms == 0 { 10_000 } else { connect_ms };
    let tcp =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(connect_ms))
            .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let read_ms = if read_ms == 0 { 30_000 } else { read_ms };
    tcp.set_read_timeout(Some(std::time::Duration::from_millis(read_ms)))
        .map_err(|e| format!("read-timeout: {e}"))?;
    Ok(tcp)
}

/// Connect a plain TCP stream with default timeouts, for the async socket /
/// WebSocket workers (editor side). Thin wrapper over [`tcp_connect_impl`].
pub(crate) fn tcp_connect_for_async(host: &str, port: u16) -> Result<std::net::TcpStream, String> {
    tcp_connect_impl(host, port, 0, 0)
}

/// Wrap an already-connected TCP stream in a rustls client session against
/// `host` (the SNI / cert name). The handshake completes lazily on the first
/// read/write, so a bad certificate surfaces as a first-recv error. Shared by
/// `tls-connect` (fresh socket) and `tls-upgrade` (STARTTLS on a live socket).
pub(crate) fn tls_wrap(
    tcp: std::net::TcpStream,
    host: &str,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>, String> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|e| format!("server name {host}: {e}"))?;
    let conn = rustls::ClientConnection::new(tls_client_config(), name)
        .map_err(|e| format!("tls session: {e}"))?;
    Ok(rustls::StreamOwned::new(conn, tcp))
}

// --- blocking send / receive -------------------------------------------------

/// Write all of `bytes` to connection `id`; the backing primitive for
/// `socket-send` / `tls-send`.
pub(crate) fn socket_send_impl(id: usize, bytes: &[u8]) -> bool {
    use std::io::Write;
    let mut conns = CONNS.lock();
    match conns.get_mut(&id) {
        Some(conn) => {
            let s = conn.reader.get_mut();
            match s.write_all(bytes) {
                Ok(()) => s.flush().is_ok(),
                Err(e) => {
                    set_last_error(format!("send: {e}"));
                    false
                }
            }
        }
        None => {
            set_last_error(format!("send: no connection {id}"));
            false
        }
    }
}

/// Read one line (through `\n`, inclusive) from connection `id` as a
/// byte-preserving latin-1 string. Backs `socket-recv-line` / `tls-recv-line`.
pub(crate) fn socket_recv_line_impl(id: usize) -> String {
    use std::io::BufRead;
    let mut conns = CONNS.lock();
    let Some(conn) = conns.get_mut(&id) else {
        set_last_error(format!("recv-line: no connection {id}"));
        return String::new();
    };
    let mut buf = std::mem::take(&mut conn.pending);
    if let Some(i) = buf.iter().position(|&b| b == b'\n') {
        conn.pending = buf.split_off(i + 1);
        return latin1(&buf);
    }
    // `read_until` appends whatever it got before an error to `buf`; those
    // bytes are already out of the reader, so keep them for the next call.
    match conn.reader.read_until(b'\n', &mut buf) {
        Ok(0) if buf.is_empty() => {
            set_last_error("recv-line: connection closed".into());
            String::new()
        }
        Ok(_) => latin1(&buf),
        Err(e) => {
            conn.pending = buf;
            set_last_error(format!("recv-line: {e}"));
            String::new()
        }
    }
}

/// Ceiling on a single `recv-bytes` (256 MiB). `n` is usually a server-quoted
/// protocol length (an IMAP `{NNN}` literal); an oversized value would
/// otherwise `vec![0u8; n]`-abort the whole process. Above the cap we error
/// rather than pre-allocate.
const SOCKET_RECV_MAX: usize = 256 * 1024 * 1024;

/// Read exactly `n` bytes from connection `id`. Backs `socket-recv-bytes` /
/// `tls-recv-bytes`.
pub(crate) fn socket_recv_bytes_impl(id: usize, n: usize) -> String {
    use std::io::Read;
    if n > SOCKET_RECV_MAX {
        set_last_error(format!("recv-bytes: length {n} exceeds cap"));
        return String::new();
    }
    let mut conns = CONNS.lock();
    let Some(conn) = conns.get_mut(&id) else {
        set_last_error(format!("recv-bytes: no connection {id}"));
        return String::new();
    };
    let mut buf = std::mem::take(&mut conn.pending);
    if buf.len() >= n {
        conn.pending = buf.split_off(n);
        return latin1(&buf);
    }
    // Read the remainder piecewise (not `read_exact`, whose partial bytes are
    // unspecified on error) so a timeout keeps what already arrived.
    let mut have = buf.len();
    buf.resize(n, 0);
    while have < n {
        match conn.reader.read(&mut buf[have..]) {
            Ok(0) => {
                buf.truncate(have);
                conn.pending = buf;
                set_last_error("recv-bytes: connection closed".into());
                return String::new();
            }
            Ok(k) => have += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                buf.truncate(have);
                conn.pending = buf;
                set_last_error(format!("recv-bytes: {e}"));
                return String::new();
            }
        }
    }
    latin1(&buf)
}
