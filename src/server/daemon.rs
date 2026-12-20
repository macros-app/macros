//! Edit-server listener loop, waiting-client registry, and lifecycle.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::protocol::{
    MAX_REQUEST, REQUEST_TIMEOUT, Reply, Request, WRITE_TIMEOUT, encode, parse_request,
};
#[cfg(unix)]
use super::transport::bind_unix;
use super::transport::{Stream, Transport, bind_tcp, default_path, read_tcp_file, token_matches};

// ── Server ──────────────────────────────────────────────────────────────────

/// A connected client, owning the connection's write half.
pub struct Client {
    pub(super) id: u64,
    pub(super) out: Box<dyn Stream>,
}

impl Client {
    /// Send `reply`; false when the client has gone away.
    pub fn send(&mut self, reply: &Reply) -> bool {
        self.out.write_all(encode(reply).as_bytes()).is_ok() && self.out.flush().is_ok()
    }
}

/// A request handed to the editor, with the client to answer.
pub struct Incoming {
    pub request: Request,
    pub client: Client,
}

/// Where accepted requests go (the editor's UI thread, in the app).
pub type Dispatch = Arc<dyn Fn(Incoming) + Send + Sync>;

/// A listening server. Dropping it stops listening and removes its file.
pub struct Server {
    pub path: PathBuf,
    transport: Transport,
    stop: Arc<AtomicBool>,
}

pub(super) static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);

impl Server {
    /// Listen at `path` on its own thread, handing each valid request to
    /// `dispatch`. Fails with `AddrInUse` when another live server owns `path`.
    pub fn start(path: &Path, transport: Transport, dispatch: Dispatch) -> std::io::Result<Server> {
        let (listener, token) = match transport {
            #[cfg(unix)]
            Transport::Unix => (bind_unix(path)?, String::new()),
            Transport::Tcp => bind_tcp(path)?,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let token = Arc::new(token);
        std::thread::Builder::new()
            .name("edit-server".into())
            .spawn(move || {
                loop {
                    let stream = listener.accept();
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    let (dispatch, token) = (dispatch.clone(), token.clone());
                    let _ = std::thread::Builder::new()
                        .name("edit-client".into())
                        .spawn(move || serve(stream, &token, &dispatch));
                }
            })?;
        Ok(Server {
            path: path.to_path_buf(),
            transport,
            stop,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocked `accept` so the thread sees the flag and exits
        // (dropping the listener), then remove the file so clients fall back.
        match self.transport {
            #[cfg(unix)]
            Transport::Unix => {
                let _ = std::os::unix::net::UnixStream::connect(&self.path);
            }
            Transport::Tcp => {
                if let Ok((addr, _)) = read_tcp_file(&self.path)
                    && let Ok(addr) = addr.parse()
                {
                    let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(300));
                }
            }
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// One connection: read and check the request, dispatch it, then keep the read
/// half open to notice the client leaving (a `git commit` killed with C-c), so
/// its buffers stop counting as waited on.
fn serve(stream: Box<dyn Stream>, token: &str, dispatch: &Dispatch) {
    stream.set_timeouts(Some(REQUEST_TIMEOUT), Some(WRITE_TIMEOUT));
    let Ok(out) = stream.try_clone_box() else {
        return;
    };
    let mut client = Client {
        id: NEXT_CLIENT.fetch_add(1, Ordering::SeqCst),
        out,
    };
    let mut reader = BufReader::new(stream.take(MAX_REQUEST));
    let mut line = String::new();
    let checked = match reader.read_line(&mut line) {
        Ok(0) => return,
        Ok(_) if !line.ends_with('\n') => Err("request too long or not terminated".to_string()),
        Ok(_) => parse_request(&line).and_then(|request| {
            if token.is_empty() || token_matches(&request.token, token) {
                Ok(request)
            } else {
                Err("bad token".to_string())
            }
        }),
        Err(e) => Err(format!("reading request: {e}")),
    };
    let request = match checked {
        Ok(request) => request,
        Err(message) => {
            client.send(&Reply::Error { message });
            return;
        }
    };
    let id = client.id;
    dispatch(Incoming { request, client });
    // The client sends nothing more: this read ends when it disconnects.
    let mut stream = reader.into_inner().into_inner();
    stream.set_timeouts(None, None);
    let mut sink = [0u8; 64];
    while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
    forget(id);
}

// ── Waiting clients ─────────────────────────────────────────────────────────

/// A `--wait` client and the files (as editor file identities) it still waits on.
struct Waiting {
    client: Client,
    files: HashSet<PathBuf>,
    /// Files whose buffers the server created for this client; killed when done
    /// (Emacs `server-kill-new-buffers`), so the next `git commit` rereads.
    created: HashSet<PathBuf>,
}

static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

/// Hold `client` until every one of `files` is [`release`]d. With no files it
/// is done at once.
pub fn hold(mut client: Client, files: HashSet<PathBuf>, created: HashSet<PathBuf>) {
    if files.is_empty() {
        client.send(&Reply::Done);
        return;
    }
    WAITING.lock().unwrap().push(Waiting {
        client,
        files,
        created,
    });
}

/// What [`release`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Released {
    /// Some client was waiting on the file.
    pub waited: bool,
    /// The server created the file's buffer for a client.
    pub created: bool,
    /// Clients that are now done (and were told so).
    pub finished: usize,
}

/// The user is done with `file`: drop it from every waiting client, and tell
/// each client with nothing left that it's done.
pub fn release(file: &Path) -> Released {
    let mut out = Released::default();
    let mut waiting = WAITING.lock().unwrap();
    waiting.retain_mut(|w| {
        if !w.files.remove(file) {
            return true;
        }
        out.waited = true;
        out.created |= w.created.remove(file);
        if !w.files.is_empty() {
            return true;
        }
        w.client.send(&Reply::Done);
        out.finished += 1;
        false
    });
    out
}

/// Whether any client is waiting at all (a cheap check before computing a
/// file identity).
pub fn any_waiting() -> bool {
    !WAITING.lock().unwrap().is_empty()
}

/// Whether some client is waiting on `file`.
pub fn is_waited_on(file: &Path) -> bool {
    WAITING
        .lock()
        .unwrap()
        .iter()
        .any(|w| w.files.contains(file))
}

/// Every file some client still waits on, oldest client first.
pub fn waited_files() -> Vec<PathBuf> {
    let waiting = WAITING.lock().unwrap();
    let mut out: Vec<PathBuf> = Vec::new();
    for file in waiting.iter().flat_map(|w| w.files.iter()) {
        if !out.contains(file) {
            out.push(file.clone());
        }
    }
    out
}

/// The client disconnected: stop holding it.
fn forget(id: u64) {
    WAITING.lock().unwrap().retain(|w| w.client.id != id);
}

// ── The process-wide server ────────────────────────────────────────────────

static DISPATCH: OnceLock<Dispatch> = OnceLock::new();
static RUNNING: Mutex<Option<Server>> = Mutex::new(None);

/// Install where requests go; `main` calls this once at startup. Without it
/// (unit tests) [`reconcile`] refuses to start.
pub fn set_dispatch(dispatch: Dispatch) {
    let _ = DISPATCH.set(dispatch);
}

/// What [`reconcile`] did.
#[derive(Debug, PartialEq)]
pub enum Status {
    Started(PathBuf),
    Stopped,
    Unchanged,
    /// Another Macros (a second app instance) is already serving this path.
    OtherInstance(PathBuf),
}

/// Start or stop this process's server to match the `server` option.
pub fn reconcile(enabled: bool) -> Result<Status, String> {
    let mut running = RUNNING.lock().unwrap();
    match (enabled, running.is_some()) {
        (true, true) | (false, false) => Ok(Status::Unchanged),
        (false, true) => {
            *running = None;
            Ok(Status::Stopped)
        }
        (true, false) => {
            let dispatch = DISPATCH
                .get()
                .ok_or("the edit server is unavailable here")?
                .clone();
            let path = default_path();
            match Server::start(&path, Transport::native(), dispatch) {
                Ok(server) => {
                    *running = Some(server);
                    Ok(Status::Started(path))
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    Ok(Status::OtherInstance(path))
                }
                Err(e) => Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

/// The running server's path, if this process is serving.
pub fn running_path() -> Option<PathBuf> {
    RUNNING.lock().unwrap().as_ref().map(|s| s.path.clone())
}
