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

/// Parsed `macros --client` arguments.
#[derive(Debug, Default, PartialEq)]
pub struct ClientArgs {
    pub wait: bool,
    pub files: Vec<FileArg>,
    /// `--alternate-editor`: run instead when no server answers.
    pub alternate_editor: Option<String>,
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
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let args = match parse_client_args(argv, &cwd) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("macros: {e}\n{CLIENT_USAGE}");
            return 2;
        }
    };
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
            Ok(exe) => std::process::Command::new(exe),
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
