//! The edit server, Emacs `server-start` / `emacsclient` style: a running
//! Macros listens on a per-user local socket, and `macros --client FILE…`
//! hands files to it instead of starting a second editor. With `--wait` (the
//! default, as with emacsclient) the client blocks until the user is done with
//! every file it sent — `C-x #` (`server-edit`) saves and releases a buffer —
//! so `EDITOR="macros --client"` works for `git commit`.
//!
//! Transport: on Unix, a socket at `$XDG_RUNTIME_DIR/macros/server` (or
//! `$TMPDIR/macros-<uid>/server`), in a directory only the user can enter and
//! with mode 0600, so the file system is the access check. Windows has no such
//! socket permissions, so there the server listens on an ephemeral 127.0.0.1
//! port and writes `ADDRESS TOKEN` to `%LOCALAPPDATA%\macros\server`; every
//! request must carry that random token (Emacs's `server-use-tcp` scheme).
//!
//! Protocol (version [`PROTOCOL_VERSION`]): newline-delimited JSON. The client
//! sends one [`Request`]; the server answers [`Reply::Opened`] once the files
//! are visited and, for a waiting client, [`Reply::Done`] once all of them
//! have been released. Any problem is a [`Reply::Error`].
//!
//! This module has no editor access: requests reach the UI through the
//! dispatch function `main.rs` installs ([`set_dispatch`]), and the editor
//! reports finished buffers back through [`hold`] / [`release`].

mod client;
mod daemon;
mod protocol;
mod transport;

#[cfg(test)]
pub use client::test_client;
pub use client::{
    run_client, should_detach_from_cli_shim, spawn_detached_gui, try_handoff_to_running,
};
pub use daemon::{
    Incoming, Status, any_waiting, hold, is_waited_on, reconcile, release, running_path,
    set_dispatch, waited_files,
};
pub use protocol::Reply;

#[cfg(test)]
use client::{
    CallerContext, ClientArgs, ClientOutcome, LaunchHandoff, args_request_wait, connect,
    parse_client_args, parse_launch_handoff_args, send,
};
#[cfg(test)]
use daemon::{Dispatch, Server};
#[cfg(test)]
pub use protocol::{FileArg, PROTOCOL_VERSION, Request};
#[cfg(test)]
use protocol::{encode, parse_request};
#[cfg(test)]
use transport::{Transport, read_tcp_file, token_matches};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn client_args_parse_flags_positions_and_paths() {
        let cwd = Path::new("/work");
        let parsed = parse_client_args(
            args(&["--client", "-n", "+12:3", "a.rs", "/abs/b.md", "+7", "c"]),
            cwd,
        )
        .unwrap();
        assert!(!parsed.wait);
        assert_eq!(
            parsed.files,
            vec![
                FileArg {
                    path: "/work/a.rs".into(),
                    line: Some(12),
                    column: Some(3)
                },
                FileArg {
                    path: "/abs/b.md".into(),
                    line: None,
                    column: None
                },
                FileArg {
                    path: "/work/c".into(),
                    line: Some(7),
                    column: None
                },
            ]
        );
        // Waiting is the default, as with emacsclient.
        let parsed = parse_client_args(args(&["x"]), cwd).unwrap();
        assert!(parsed.wait);
        let parsed = parse_client_args(
            args(&["--alternate-editor=vi", "--", "-dash", "+notnum"]),
            cwd,
        )
        .unwrap();
        assert_eq!(parsed.alternate_editor.as_deref(), Some("vi"));
        assert_eq!(parsed.files[0].path, Path::new("/work/-dash"));
        assert_eq!(parsed.files[1].path, Path::new("/work/+notnum"));
        assert!(parse_client_args(args(&["--bogus"]), cwd).is_err());
        assert!(parse_client_args(args(&["-a"]), cwd).is_err());
    }

    #[test]
    fn launch_handoff_args_handle_external_terminal_and_activate_cases() {
        let external = CallerContext::from_parts(Some(PathBuf::from("/proj")), None, None);
        assert!(!external.inside_macros);
        assert_eq!(external.term_id, None);

        // External bare `macros` -> new tab group rooted at cwd.
        let LaunchHandoff::TryServer(bare) = parse_launch_handoff_args(args(&[]), &external) else {
            panic!("expected TryServer");
        };
        assert!(!bare.wait);
        assert!(bare.files.is_empty());
        assert!(bare.new_tab_group);
        assert!(!bare.inside_macros);
        assert_eq!(bare.cwd, Some(PathBuf::from("/proj")));

        // External `macros +10:4 a.rs` -> opens file in running editor, no new tab group.
        let LaunchHandoff::TryServer(open) =
            parse_launch_handoff_args(args(&["+10:4", "a.rs"]), &external)
        else {
            panic!("expected TryServer");
        };
        assert!(!open.wait);
        assert!(!open.new_tab_group);
        assert_eq!(
            open.files,
            vec![FileArg {
                path: PathBuf::from("/proj/a.rs"),
                line: Some(10),
                column: Some(4),
            }]
        );

        // External `macros -w a.rs` -> waits for C-x #.
        let LaunchHandoff::TryServer(waiting) =
            parse_launch_handoff_args(args(&["-w", "a.rs"]), &external)
        else {
            panic!("expected TryServer");
        };
        assert!(waiting.wait);

        // Launcher `--activate` or macOS `-psn_0_...` -> focus only, no new tab group.
        for flag in ["--activate", "-psn_0_12345"] {
            let LaunchHandoff::TryServer(act) = parse_launch_handoff_args(args(&[flag]), &external)
            else {
                panic!("expected TryServer for {flag}");
            };
            assert!(act.files.is_empty());
            assert!(!act.new_tab_group);
        }

        // Escape hatches bypass handoff.
        for bypass in [
            args(&["--new-window"]),
            args(&["-N", "a.rs"]),
            args(&["--standalone"]),
            args(&["--attach", "box"]),
        ] {
            assert_eq!(
                parse_launch_handoff_args(bypass, &external),
                LaunchHandoff::NewInstance
            );
        }

        // Inside a Macros embedded terminal: never spawns a new tab group unless forced.
        let inside = CallerContext::from_parts(Some(PathBuf::from("/proj")), Some("1"), Some("42"));
        assert!(inside.inside_macros);
        assert_eq!(inside.term_id, Some(42));

        let LaunchHandoff::TryServer(inside_bare) = parse_launch_handoff_args(args(&[]), &inside)
        else {
            panic!("expected TryServer");
        };
        assert!(inside_bare.inside_macros);
        assert_eq!(inside_bare.term_id, Some(42));
        assert!(!inside_bare.new_tab_group);
        assert!(inside_bare.files.is_empty());

        let LaunchHandoff::TryServer(inside_file) =
            parse_launch_handoff_args(args(&["notes.md"]), &inside)
        else {
            panic!("expected TryServer");
        };
        assert!(inside_file.inside_macros);
        assert_eq!(inside_file.term_id, Some(42));
        assert!(!inside_file.new_tab_group);
        assert_eq!(inside_file.files.len(), 1);

        // Falsey INSIDE_MACROS values do not count as inside Macros.
        let falsey = CallerContext::from_parts(None, Some("0"), None);
        assert!(!falsey.inside_macros);
    }

    #[test]
    fn args_request_wait_respects_double_dash() {
        assert!(args_request_wait(&args(&["-w", "a.rs"])));
        assert!(args_request_wait(&args(&["a.rs", "--wait"])));
        assert!(!args_request_wait(&args(&[])));
        assert!(!args_request_wait(&args(&["a.rs"])));
        assert!(!args_request_wait(&args(&["--", "-w"])));
        assert!(!args_request_wait(&args(&["--", "--wait"])));
    }

    #[test]
    fn requests_and_replies_round_trip() {
        let request = Request {
            version: PROTOCOL_VERSION,
            token: String::new(),
            wait: true,
            files: vec![FileArg {
                path: "/tmp/COMMIT_EDITMSG".into(),
                line: Some(1),
                column: None,
            }],
            cwd: Some("/tmp".into()),
            new_tab_group: false,
            inside_macros: true,
            term_id: Some(7),
        };
        assert_eq!(parse_request(&encode(&request)).unwrap(), request);
        assert!(parse_request("{\"version\":99}").is_err());
        assert!(parse_request("not json").is_err());
        // Missing optional fields default.
        let minimal = parse_request("{\"version\":1}").unwrap();
        assert!(
            !minimal.wait
                && minimal.files.is_empty()
                && minimal.cwd.is_none()
                && !minimal.new_tab_group
                && !minimal.inside_macros
                && minimal.term_id.is_none()
        );
        for reply in [
            Reply::Opened { files: 2 },
            Reply::Done,
            Reply::Error {
                message: "x".into(),
            },
        ] {
            let back: Reply = serde_json::from_str(encode(&reply).trim()).unwrap();
            assert_eq!(back, reply);
        }
        assert_eq!(encode(&Reply::Done), "{\"reply\":\"done\"}\n");
    }

    #[test]
    fn token_comparison() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abd", "abc"));
        assert!(!token_matches("ab", "abc"));
    }

    fn temp_path(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        // Short: macOS caps socket paths near 104 bytes.
        std::env::temp_dir()
            .join(format!(
                "mcs-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ))
            .join("s")
    }

    /// A dispatch that opens nothing: it answers `Opened` and, for a waiting
    /// client, holds it on its files until the test releases them.
    fn fake_editor() -> (Dispatch, mpsc::Receiver<Vec<PathBuf>>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let dispatch: Dispatch = Arc::new(move |mut incoming: Incoming| {
            let files: Vec<PathBuf> = incoming
                .request
                .files
                .iter()
                .map(|f| f.path.clone())
                .collect();
            incoming.client.send(&Reply::Opened { files: files.len() });
            if incoming.request.wait {
                hold(
                    incoming.client,
                    files.iter().cloned().collect(),
                    HashSet::new(),
                );
            }
            tx.lock().unwrap().send(files).unwrap();
        });
        (dispatch, rx)
    }

    fn round_trip(transport: Transport, tag: &str) {
        let path = temp_path(tag);
        let (dispatch, opened) = fake_editor();
        let server = Server::start(&path, transport, dispatch.clone()).unwrap();
        // A second server on the same path sees the live one.
        let err = Server::start(&path, transport, dispatch).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);

        // No-wait: returns once the files are open.
        let file = PathBuf::from(format!("/nowhere/{tag}-a.txt"));
        let nowait = ClientArgs {
            wait: false,
            files: vec![FileArg {
                path: file.clone(),
                line: Some(3),
                column: None,
            }],
            ..ClientArgs::default()
        };
        assert_eq!(
            send(&path, transport, &nowait, || {}),
            ClientOutcome::Finished
        );
        assert_eq!(opened.recv().unwrap(), vec![file.clone()]);

        // Wait: blocks until the file is released.
        let waiting = ClientArgs {
            wait: true,
            ..nowait
        };
        let client = {
            let path = path.clone();
            std::thread::spawn(move || send(&path, transport, &waiting, || {}))
        };
        assert_eq!(opened.recv().unwrap(), vec![file.clone()]);
        assert!(is_waited_on(&file));
        let released = release(&file);
        assert!(released.waited);
        assert_eq!(released.finished, 1);
        assert_eq!(client.join().unwrap(), ClientOutcome::Finished);
        assert!(!is_waited_on(&file));

        // Stopping removes the file; clients then find no server.
        drop(server);
        assert!(!path.exists());
        assert_eq!(
            send(&path, transport, &ClientArgs::default(), || {}),
            ClientOutcome::NoServer
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_round_trip_and_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let path = temp_path("perm");
        let (dispatch, _opened) = fake_editor();
        // A stale socket (its server exited without cleanup) is taken over.
        // Bind a datagram socket rather than a listening stream socket: on
        // macOS (no atomic SOCK_CLOEXEC), a concurrent sibling test calling
        // fork() before `drop` can inherit a listening UnixListener fd and keep
        // `UnixStream::connect` succeeding after drop. A datagram socket still
        // creates an `S_IFSOCK` file that causes `UnixListener::bind` to return
        // `AddrInUse` while `UnixStream::connect` always fails.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixDatagram::bind(&path).unwrap());
        assert!(path.exists());
        let server = Server::start(&path, Transport::Unix, dispatch).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        drop(server);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        round_trip(Transport::Unix, "unix");
    }

    #[test]
    fn tcp_round_trip_and_token() {
        round_trip(Transport::Tcp, "tcp");

        // A request with the wrong token is refused.
        let path = temp_path("tok");
        let (dispatch, _opened) = fake_editor();
        let _server = Server::start(&path, Transport::Tcp, dispatch).unwrap();
        let (addr, _) = read_tcp_file(&path).unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        let request = Request {
            version: PROTOCOL_VERSION,
            token: "wrong".into(),
            wait: false,
            files: Vec::new(),
            cwd: None,
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        stream.write_all(encode(&request).as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<Reply>(line.trim()).unwrap(),
            Reply::Error {
                message: "bad token".into()
            }
        );
    }

    #[test]
    fn disconnected_clients_are_forgotten() {
        let path = temp_path("gone");
        let (dispatch, opened) = fake_editor();
        let _server = Server::start(&path, Transport::native(), dispatch).unwrap();
        let file = PathBuf::from("/nowhere/gone.txt");
        let (mut stream, token) = connect(&path, Transport::native()).unwrap();
        let request = Request {
            version: PROTOCOL_VERSION,
            token,
            wait: true,
            files: vec![FileArg {
                path: file.clone(),
                line: None,
                column: None,
            }],
            cwd: None,
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        stream.write_all(encode(&request).as_bytes()).unwrap();
        opened.recv().unwrap();
        assert!(is_waited_on(&file));
        drop(stream);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while is_waited_on(&file) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_waited_on(&file));
    }
}
