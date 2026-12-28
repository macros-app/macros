//! CLI client (`macros --client`) argument parsing and request delivery.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
#[cfg(test)]
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::Duration;

#[cfg(test)]
use super::daemon::{Client, NEXT_CLIENT};
use super::protocol::{FileArg, PROTOCOL_VERSION, Reply, Request, encode};
use super::transport::{Stream, Transport, default_path, read_tcp_file};

// ── The client (`macros --client`) ─────────────────────────────────────────

/// Ambient context captured from the calling shell environment.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CallerContext {
    pub cwd: Option<PathBuf>,
    pub inside_macros: bool,
    pub term_id: Option<u64>,
}

impl CallerContext {
    /// Capture caller context from the current process environment.
    pub fn from_env() -> Self {
        let cwd = std::env::current_dir().ok();
        let inside_env = std::env::var("INSIDE_MACROS").ok();
        let term_env = std::env::var("MACROS_TERM_ID").ok();
        Self::from_parts(cwd, inside_env.as_deref(), term_env.as_deref())
    }

    pub(crate) fn from_parts(
        cwd: Option<PathBuf>,
        inside_macros: Option<&str>,
        term_id: Option<&str>,
    ) -> Self {
        let parsed_term_id = term_id.and_then(|v| v.trim().parse::<u64>().ok());
        let inside = parsed_term_id.is_some()
            || inside_macros.is_some_and(|v| {
                let t = v.trim();
                !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
            });
        Self {
            cwd,
            inside_macros: inside,
            term_id: parsed_term_id,
        }
    }
}

/// Parsed `macros --client` (or single-instance handoff) arguments.
#[derive(Debug, Default, PartialEq)]
pub struct ClientArgs {
    pub wait: bool,
    pub files: Vec<FileArg>,
    /// `--alternate-editor`: run instead when no server answers.
    pub alternate_editor: Option<String>,
    /// Caller working directory.
    pub cwd: Option<PathBuf>,
    /// Create a new workspace tab group when opening without files.
    pub new_tab_group: bool,
    /// Invoked from an embedded Macros terminal (`INSIDE_MACROS=1`).
    pub inside_macros: bool,
    /// Embedded terminal ID (`MACROS_TERM_ID`), if any.
    pub term_id: Option<u64>,
}

pub const CLIENT_USAGE: &str = "usage: macros --client [--wait | -n] [--alternate-editor CMD] \
                                [+LINE[:COLUMN]] FILE...";

/// Parse the arguments after `--client`. Relative paths resolve against `cwd`;
/// `+LINE[:COLUMN]` positions the file after it.
pub fn parse_client_args(
    args: impl IntoIterator<Item = String>,
    cwd: &Path,
) -> Result<ClientArgs, String> {
    let mut out = ClientArgs {
        wait: true,
        ..Default::default()
    };
    let mut position: Option<(usize, Option<usize>)> = None;
    let mut args = args.into_iter();
    let mut files_only = false;
    while let Some(arg) = args.next() {
        if !files_only {
            match arg.as_str() {
                "--client" => continue,
                "-w" | "--wait" => {
                    out.wait = true;
                    continue;
                }
                "-n" | "--no-wait" => {
                    out.wait = false;
                    continue;
                }
                "-a" | "--alternate-editor" => {
                    let cmd = args.next().ok_or(format!("{arg} needs a command"))?;
                    out.alternate_editor = Some(cmd);
                    continue;
                }
                "--" => {
                    files_only = true;
                    continue;
                }
                _ => {}
            }
            if let Some(cmd) = arg.strip_prefix("--alternate-editor=") {
                out.alternate_editor = Some(cmd.to_string());
                continue;
            }
            if let Some(spec) = arg.strip_prefix('+')
                && let Some(parsed) = parse_position(spec)
            {
                position = Some(parsed);
                continue;
            }
            if arg.len() > 1 && arg.starts_with('-') {
                return Err(format!("unknown option {arg}"));
            }
        }
        let (line, column) = position.take().map_or((None, None), |(l, c)| (Some(l), c));
        out.files.push(FileArg {
            path: cwd.join(&arg),
            line,
            column,
        });
    }
    Ok(out)
}

/// Outcome of parsing normal `macros [OPTIONS] [FILE...]` arguments for
/// optional handoff to an already-running Macros instance.
#[derive(Debug, PartialEq)]
pub enum LaunchHandoff {
    /// Bypass single-instance handoff and start a new GUI process (e.g.
    /// `--new-window`, or multiplexer `--attach` flags).
    NewInstance,
    /// Attempt to hand off to an already-running edit server; if none answers,
    /// fall back to launching a fresh GUI process.
    TryServer(ClientArgs),
}

/// Parse normal `macros` CLI arguments (everything after `argv[0]`) to decide
/// whether to hand off to a running instance.
///
/// Behavior when Macros is already running:
/// - `macros file.rs` (from external shell or Macros terminal): opens `file.rs`
///   in the running editor (non-blocking by default; `-w`/`--wait` blocks until
///   `C-x #`).
/// - `macros` (no files, from external shell): focuses the running editor and
///   starts a new workspace tab group rooted at the shell's `cwd`.
/// - `macros` (no files, from inside a Macros terminal where `INSIDE_MACROS=1`):
///   opens a new buffer within the current/terminal tab group instead of
///   starting a new tab group.
/// - `macros --activate` (no files, e.g. from OS app launcher): focuses the
///   running editor without creating a new tab group.
/// - `macros --new-window` / `-N` / `--standalone` or multiplexer flags: always
///   starts a fresh GUI instance.
pub fn parse_launch_handoff_args(
    args: impl IntoIterator<Item = String>,
    ctx: &CallerContext,
) -> LaunchHandoff {
    let cwd = ctx.cwd.clone().unwrap_or_else(|| PathBuf::from("."));
    let mut wait = false;
    let mut activate_only = false;
    let mut force_new_tab_group = false;
    let mut files = Vec::new();
    let mut position: Option<(usize, Option<usize>)> = None;
    let mut files_only = false;

    for arg in args {
        if !files_only {
            match arg.as_str() {
                "-N" | "--new-window" | "--standalone" => return LaunchHandoff::NewInstance,
                "--attach"
                | "--multiplexer-attach"
                | "--multiplexer-name"
                | "--multiplexer-ephemeral" => return LaunchHandoff::NewInstance,
                "-w" | "--wait" => {
                    wait = true;
                    continue;
                }
                "-n" | "--no-wait" => {
                    wait = false;
                    continue;
                }
                "--activate" => {
                    activate_only = true;
                    continue;
                }
                "--new-tab-group" => {
                    force_new_tab_group = true;
                    continue;
                }
                "--" => {
                    files_only = true;
                    continue;
                }
                a if a.starts_with("-psn_") => {
                    // macOS LaunchServices process serial number flag.
                    activate_only = true;
                    continue;
                }
                _ => {}
            }
            if let Some(spec) = arg.strip_prefix('+')
                && let Some(parsed) = parse_position(spec)
            {
                position = Some(parsed);
                continue;
            }
            if arg.len() > 1 && arg.starts_with('-') {
                // Unknown launch flag: ignore for handoff (consistent with
                // `parse_gui_args`) rather than misinterpreting as a filename.
                continue;
            }
        }
        let (line, column) = position.take().map_or((None, None), |(l, c)| (Some(l), c));
        files.push(FileArg {
            path: cwd.join(&arg),
            line,
            column,
        });
    }

    let new_tab_group = if !files.is_empty() {
        false
    } else if force_new_tab_group {
        true
    } else {
        !ctx.inside_macros && !activate_only
    };

    LaunchHandoff::TryServer(ClientArgs {
        wait,
        files,
        alternate_editor: None,
        cwd: ctx.cwd.clone(),
        new_tab_group,
        inside_macros: ctx.inside_macros,
        term_id: ctx.term_id,
    })
}

/// Try handing a normal `macros` CLI invocation off to an already-running
/// Macros instance via the edit server. Returns `Some(exit_code)` if the
/// running instance handled it (or returned an error), or `None` when this
/// process should continue booting the GUI (no server listening, or
/// `--new-window` / multiplexer flags were passed).
pub fn try_handoff_to_running(argv: &[String]) -> Option<i32> {
    if std::env::var_os("MACROS_NO_HANDOFF").is_some() {
        return None;
    }
    let ctx = CallerContext::from_env();
    let LaunchHandoff::TryServer(args) = parse_launch_handoff_args(argv.iter().cloned(), &ctx)
    else {
        return None;
    };
    let wait = args.wait;
    let outcome = send(&default_path(), Transport::native(), &args, || {
        if wait {
            eprintln!("Waiting for Macros... (C-x # when done)");
        }
    });
    match outcome {
        ClientOutcome::NoServer => None,
        ClientOutcome::Finished => Some(0),
        ClientOutcome::Failed(message) => {
            eprintln!("macros: {message}");
            Some(1)
        }
    }
}

/// True when `argv` contains `-w` or `--wait` before `--`.
pub(crate) fn args_request_wait(argv: &[String]) -> bool {
    for arg in argv {
        match arg.as_str() {
            "--" => return false,
            "-w" | "--wait" => return true,
            _ => {}
        }
    }
    false
}

/// True when `macros` was launched via the Windows console shim (`macros.com`,
/// which sets `MACROS_CLI_SHIM=1`) and is about to start a fresh GUI window
/// without `-w`/`--wait`. Detaching lets the caller's shell prompt return
/// immediately instead of blocking until the GUI window closes.
pub fn should_detach_from_cli_shim(argv: &[String]) -> bool {
    let from_shim = std::env::var("MACROS_CLI_SHIM").is_ok_and(|v| v.trim() == "1");
    from_shim && !args_request_wait(argv)
}

/// Re-spawn the current executable detached with null stdio (so the console
/// shim's piped stdout/stderr close immediately) and `MACROS_NO_HANDOFF=1` (so
/// the fresh GUI skips a redundant server probe).
pub fn spawn_detached_gui(argv: &[String]) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("macros: cannot locate executable to launch GUI: {e}");
            return 1;
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(argv)
        .env_remove("MACROS_CLI_SHIM")
        .env("MACROS_NO_HANDOFF", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("macros: failed to launch GUI: {e}");
            1
        }
    }
}

/// `LINE` or `LINE:COLUMN` (1-based; 0 is read as 1).
fn parse_position(spec: &str) -> Option<(usize, Option<usize>)> {
    let (line, column) = match spec.split_once(':') {
        Some((l, c)) => (l, Some(c.parse::<usize>().ok()?.max(1))),
        None => (spec, None),
    };
    Some((line.parse::<usize>().ok()?.max(1), column))
}

/// Connect to the server at `path`, returning the stream and the token to send.
pub(super) fn connect(
    path: &Path,
    transport: Transport,
) -> std::io::Result<(Box<dyn Stream>, String)> {
    match transport {
        #[cfg(unix)]
        Transport::Unix => Ok((
            Box::new(std::os::unix::net::UnixStream::connect(path)?),
            String::new(),
        )),
        Transport::Tcp => {
            let (addr, token) = read_tcp_file(path)?;
            let addr = addr.parse().map_err(std::io::Error::other)?;
            let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
            Ok((Box::new(stream), token))
        }
    }
}

/// How a client run ended.
#[derive(Debug, PartialEq)]
pub enum ClientOutcome {
    /// No server answered at `path` (fall back to another editor).
    NoServer,
    /// The files were opened and, when waiting, released.
    Finished,
    Failed(String),
}

/// Send `args` to the server at `path` and, when waiting, block until it says
/// done. `on_opened` runs once the files are open (the CLI prints a hint).
pub fn send(
    path: &Path,
    transport: Transport,
    args: &ClientArgs,
    on_opened: impl FnOnce(),
) -> ClientOutcome {
    let Ok((mut stream, token)) = connect(path, transport) else {
        return ClientOutcome::NoServer;
    };
    let request = Request {
        version: PROTOCOL_VERSION,
        token,
        wait: args.wait,
        files: args.files.clone(),
        cwd: args.cwd.clone(),
        new_tab_group: args.new_tab_group,
        inside_macros: args.inside_macros,
        term_id: args.term_id,
    };
    if let Err(e) = stream.write_all(encode(&request).as_bytes()) {
        return ClientOutcome::Failed(format!("sending to the server: {e}"));
    }
    let mut on_opened = Some(on_opened);
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => {
                return ClientOutcome::Failed("the server closed the connection".into());
            }
            Ok(_) => {}
        }
        match serde_json::from_str::<Reply>(line.trim()) {
            Ok(Reply::Opened { .. }) => {
                if let Some(f) = on_opened.take() {
                    f();
                }
                if !args.wait {
                    return ClientOutcome::Finished;
                }
            }
            Ok(Reply::Done) => return ClientOutcome::Finished,
            Ok(Reply::Error { message }) => return ClientOutcome::Failed(message),
            Err(e) => return ClientOutcome::Failed(format!("bad reply from the server: {e}")),
        }
    }
}

/// `macros --client …`: the whole client process. Returns the exit code.
pub fn run_client(argv: Vec<String>) -> i32 {
    let ctx = CallerContext::from_env();
    let cwd = ctx.cwd.clone().unwrap_or_else(|| PathBuf::from("."));
    let mut args = match parse_client_args(argv, &cwd) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("macros: {e}\n{CLIENT_USAGE}");
            return 2;
        }
    };
    args.cwd = ctx.cwd;
    args.inside_macros = ctx.inside_macros;
    args.term_id = ctx.term_id;
    let wait = args.wait;
    let outcome = send(&default_path(), Transport::native(), &args, || {
        if wait {
            eprintln!("Waiting for Macros... (C-x # when done)");
        }
    });
    match outcome {
        ClientOutcome::Finished => 0,
        ClientOutcome::Failed(message) => {
            eprintln!("macros: {message}");
            1
        }
        ClientOutcome::NoServer => fallback(&args),
    }
}

/// No server: run `--alternate-editor` (or `$ALTERNATE_EDITOR`) on the files,
/// else start Macros itself on them — waiting for it to exit when the client
/// was asked to wait.
fn fallback(args: &ClientArgs) -> i32 {
    let files: Vec<&Path> = args.files.iter().map(|f| f.path.as_path()).collect();
    let alternate = args
        .alternate_editor
        .clone()
        .or_else(|| std::env::var("ALTERNATE_EDITOR").ok())
        .filter(|cmd| !cmd.trim().is_empty());
    let mut command = match &alternate {
        Some(cmd) => {
            let mut words = cmd.split_whitespace();
            let mut command = std::process::Command::new(words.next().unwrap_or_default());
            command.args(words);
            command
        }
        None => match std::env::current_exe() {
            Ok(exe) => {
                let mut cmd = std::process::Command::new(exe);
                cmd.arg("--new-window");
                cmd
            }
            Err(e) => {
                eprintln!("macros: no server running, and can't start Macros: {e}");
                return 1;
            }
        },
    };
    command.args(&files);
    if args.wait || alternate.is_some() {
        match command.status() {
            Ok(status) => status.code().unwrap_or(1),
            Err(e) => {
                eprintln!("macros: no server running, and the fallback failed: {e}");
                1
            }
        }
    } else {
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match command.spawn() {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("macros: no server running, and can't start Macros: {e}");
                1
            }
        }
    }
}

/// A client connected over loopback, and the far end it replies to — for
/// editor tests that drive [`Incoming`] requests without a server.
#[cfg(test)]
pub fn test_client() -> (Client, BufReader<TcpStream>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let far = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (near, _) = listener.accept().unwrap();
    let client = Client {
        id: NEXT_CLIENT.fetch_add(1, Ordering::SeqCst),
        out: Box::new(near),
    };
    (client, BufReader::new(far))
}
