use std::collections::HashMap;

use ropey::Rope;

use super::*;
use crate::git::diff_line_marks;
use crate::script::convert::fuzzy_rank;

#[test]
fn diff_line_marks_classifies_add_modify_delete() {
    use crate::editor::DiffMark::*;
    // Added lines at the end.
    let m = diff_line_marks("a\nb\n", "a\nb\nc\nd\n");
    assert_eq!(m, vec![(2, Added), (3, Added)]);

    // A modified middle line.
    let m = diff_line_marks("a\nb\nc\n", "a\nB\nc\n");
    assert_eq!(m, vec![(1, Modified)]);

    // A deletion rides the line that now follows the removed text.
    let m = diff_line_marks("a\nb\nc\nd\n", "a\nd\n");
    assert_eq!(m, vec![(1, Removed)]);

    // A deletion at end-of-file clamps to the last remaining line.
    let m = diff_line_marks("a\nb\nc\n", "a\n");
    assert_eq!(m, vec![(0, Removed)]);

    // Untracked (empty HEAD) → every line added; identical → nothing.
    assert_eq!(diff_line_marks("", "x\ny\n"), vec![(0, Added), (1, Added)]);
    assert!(diff_line_marks("a\nb\n", "a\nb\n").is_empty());
}

#[test]
fn engine_recovers_after_error() {
    let (engine, _rx) = ScriptEngine::new();
    // Define a function, then call a NONEXISTENT one (free-identifier
    // error) — mirrors the visual-mode eval-region repro.
    let _ = engine.eval("(define (foobar a b) (+ a b))");
    let err = engine.eval("(message (foobarx 10 10))");
    assert!(err.is_err(), "expected free-identifier error");
    // After the error, the SAME engine must still evaluate cleanly.
    let ok = engine.eval("(foobar 10 10)");
    let value = ok.ok().and_then(|r| r.value);
    assert_eq!(value.as_deref(), Some("20"), "engine wedged after error");
}

#[test]
fn crypto_primitives_compose_pkce_challenge() {
    let (engine, _rx) = ScriptEngine::new();
    // base64url of a plain string (no padding).
    let b64 = engine.eval(r#"(base64url-encode "abc")"#).unwrap();
    assert!(
        b64.value.as_deref().unwrap().contains("YWJj"),
        "base64url-encode wrong: {:?}",
        b64.value
    );
    // RFC 7636 Appendix B vector: challenge = base64url(sha256(verifier)).
    // `(hex->base64url (sha256 verifier))` must reproduce it exactly.
    let challenge = engine
        .eval(r#"(hex->base64url (sha256 "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"))"#)
        .unwrap();
    assert!(
        challenge
            .value
            .as_deref()
            .unwrap()
            .contains("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
        "PKCE challenge wrong: {:?}",
        challenge.value
    );
    // random-bytes returns hex: 32 bytes -> 64 hex chars.
    let rnd = engine.eval("(string-length (random-bytes 32))").unwrap();
    assert_eq!(rnd.value.as_deref(), Some("64"));
}

#[test]
fn out_of_range_ports_and_sizes_raise_instead_of_wrapping() {
    let (engine, _rx) = ScriptEngine::new();
    // 70000 used to truncate to port 4464 and -1 to 65535; both now raise.
    for src in [
        r#"(tcp-listen "127.0.0.1" 70000)"#,
        r#"(tcp-listen "127.0.0.1" -1)"#,
        r#"(tcp-connect "127.0.0.1" 65536 10 10)"#,
        r#"(tcp-connect "127.0.0.1" 1 -5 10)"#,
        r#"(http-serve "127.0.0.1" 99999 "text/plain" "" 'cb)"#,
        "(http-server-stop -1)",
        "(random-bytes -1)",
        "(udp-recv 1 -1)",
    ] {
        assert!(engine.eval(src).is_err(), "{src} should raise");
    }
    // In range still works.
    let ok = engine
        .eval(r#"(tcp-listener-close (tcp-listen "127.0.0.1" 0))"#)
        .unwrap();
    assert_eq!(ok.value.as_deref(), Some("#t"));
}

#[test]
fn tls_connect_reports_failure_cleanly() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // Nothing listens on port 1 — connect must return id 0, not hang or
    // panic, and leave a readable message in tls-last-error.
    assert!(val(r#"(tls-connect "127.0.0.1" 1 500 500)"#).contains('0'));
    assert!(val("(string-length (tls-last-error))") != "0");
    // Operations on a bogus id fail soft.
    assert!(
        val("(tls-send 9999 \"x\")").contains("#f")
            || val("(tls-send 9999 \"x\")").contains("false")
    );
    assert_eq!(val("(string-length (tls-recv-line 9999))"), "0");
}

#[test]
fn tcp_listen_accept_roundtrips_over_loopback() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // A background thread connects to a listener the primitives create, so
    // accept → recv-line → send exercises the whole plain-TCP path with no
    // network. bind port 0 → the OS assigns; read it back.
    engine
        .eval(r#"(define srv (tcp-listen "127.0.0.1" 0))"#)
        .unwrap();
    assert!(
        val("(> srv 0)").contains("#t"),
        "listen failed: {}",
        val("(socket-last-error)")
    );
    let port: u16 = val("(tcp-listener-port srv)").parse().unwrap();
    let client = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(b"ping\n").unwrap();
        let mut line = String::new();
        BufReader::new(&c).read_line(&mut line).unwrap();
        line
    });
    engine.eval("(define conn (tcp-accept srv))").unwrap();
    assert!(
        val("(> conn 0)").contains("#t"),
        "accept failed: {}",
        val("(socket-last-error)")
    );
    assert!(val("(socket-recv-line conn)").contains("ping"));
    assert!(val(r#"(socket-send conn "pong\n")"#).contains("#t"));
    assert!(client.join().unwrap().contains("pong"));
    assert!(val("(socket-close conn)").contains("#t"));
    assert!(val("(tcp-listener-close srv)").contains("#t"));
}

#[test]
fn udp_datagram_roundtrips_over_loopback() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // A std UdpSocket echoes one datagram back; the primitives send hex and
    // receive "addr\nhex".
    let server = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let sport = server.local_addr().unwrap().port();
    let echo = std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let (n, from) = server.recv_from(&mut buf).unwrap();
        server.send_to(&buf[..n], from).unwrap();
    });
    engine.eval("(define u (udp-open))").unwrap();
    assert!(val("(> u 0)").contains("#t"));
    // 68656c6c6f = "hello"
    assert!(val(&format!(r#"(udp-send u "127.0.0.1" {sport} "68656c6c6f")"#)).contains("#t"));
    let got = val("(udp-recv u 64)");
    assert!(got.contains("68656c6c6f"), "udp echo wrong: {got}");
    echo.join().unwrap();
    assert!(val("(udp-close u)").contains("#t"));
}

#[test]
fn async_socket_and_ws_primitives_queue_cleanly() {
    // The async socket / WebSocket / http-request-full workers run editor-
    // side (GPUI cx.spawn), so the harness can't drive them end-to-end —
    // same as http-request / make-process. This checks the registry
    // boundary: the primitives exist, type-check their args, mint a
    // positive id, and the send/close verbs return #t (they just enqueue an
    // EditorCommand).
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    assert!(
        val(r#"(socket-connect-async "example.com" 993 #t 'on-data 'on-close)"#)
            .parse::<i64>()
            .unwrap()
            > 0
    );
    assert!(val(r#"(socket-async-send 1 "6869")"#).contains("#t"));
    assert!(val("(socket-async-close 1)").contains("#t"));
    assert!(
        val(r#"(ws-connect "wss://example.com/socket" 'on-msg 'on-close)"#)
            .parse::<i64>()
            .unwrap()
            > 0
    );
    assert!(val(r#"(ws-send 1 "hello")"#).contains("#t"));
    assert!(val("(ws-close 1)").contains("#t"));
    // http-request / http-request-full both queue and return #t.
    assert!(val(r#"(http-request-full "GET" "https://x" '() "" 'k)"#).contains("#t"));
}

#[test]
fn delete_file_removes_and_tolerates_absent() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    let dir = std::env::temp_dir().join(format!("macros-del-{}", std::process::id()));
    let f = dir.join("x.txt");
    let p = f.display();
    assert!(val(&format!(r#"(write-file-text "{p}" "hi")"#)).contains("#t"));
    assert!(val(&format!(r#"(delete-file "{p}")"#)).contains("#t"));
    assert!(val(&format!(r#"(file-exists? "{p}")"#)).contains("#f"));
    // Already-absent is #t (idempotent retract); a directory is #f.
    assert!(val(&format!(r#"(delete-file "{p}")"#)).contains("#t"));
    assert!(val(&format!(r#"(delete-file "{}")"#, dir.display())).contains("#f"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sqlite_primitives_fts5_roundtrip() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // In-memory db; create a plain table + an FTS5 virtual table, insert
    // bound rows, and query both ways.
    assert!(val(r#"(define db (sqlite-open ":memory:")) (> db 0)"#).contains("#t"));
    assert!(val(
        r#"(sqlite-exec db "CREATE TABLE t(id TEXT, n INT); CREATE VIRTUAL TABLE ft USING fts5(id, body);" (list))"#
    )
    .contains("#t"));
    assert!(
        val(r#"(sqlite-exec db "INSERT INTO t VALUES (?1, ?2)" (list "a" "7"))"#).contains("#t")
    );
    // Bound params are injection-safe: this text is stored literally.
    assert!(val(r#"(sqlite-exec db "INSERT INTO ft VALUES (?1, ?2)" (list "m1" "invoice payment overdue"))"#).contains("#t"));
    assert!(
        val(r#"(sqlite-exec db "INSERT INTO ft VALUES (?1, ?2)" (list "m2" "lunch tomorrow"))"#)
            .contains("#t")
    );
    // Column values come back US-joined (0x1f); integer coerced to text.
    let row = val(r#"(car (sqlite-query db "SELECT id, n FROM t" (list)))"#);
    assert!(row.contains("a") && row.contains('7'), "row wrong: {row:?}");
    // FTS5 MATCH: "invoice" hits m1 only; ranked query returns its id.
    let hits = val(
        r#"(sqlite-query db "SELECT id FROM ft WHERE ft MATCH ?1 ORDER BY rank" (list "invoice"))"#,
    );
    assert!(
        hits.contains("m1") && !hits.contains("m2"),
        "fts wrong: {hits:?}"
    );
    // Phrase / prefix query.
    assert!(
        val(r#"(length (sqlite-query db "SELECT id FROM ft WHERE ft MATCH ?1" (list "pay*")))"#)
            .contains('1')
    );
    assert!(val("(sqlite-close db)").contains("#t"));
    // Ops on a closed/bogus id fail soft.
    assert!(val("(sqlite-exec 9999 \"SELECT 1\" (list))").contains("#f"));
    assert_eq!(val("(length (sqlite-query 9999 \"SELECT 1\" (list)))"), "0");
}

#[test]
fn websocket_handshake_over_sock_roundtrips() {
    // Exercises the exact protocol path `ws_run` uses — our RFC 6455 client
    // handshake driven over `Sock` — against a loopback echo server.
    use net::ws::{self, Message};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = ws::accept(stream).unwrap();
        let msg = ws.read().unwrap();
        if let Message::Text(t) = msg {
            ws.send(Message::Text(format!("echo:{t}"))).unwrap();
        }
    });
    let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let sock = net::Sock::Plain(tcp);
    let mut ws =
        ws::client_with_config(&format!("ws://127.0.0.1:{port}/"), &[], sock, None).unwrap();
    ws.send(Message::Text("hi".into())).unwrap();
    let reply = ws.read().unwrap();
    assert_eq!(reply, Message::Text("echo:hi".into()));
    server.join().unwrap();
}

#[test]
fn socket_family_bogus_ids_fail_soft() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    assert!(val(r#"(tcp-connect "127.0.0.1" 1 500 500)"#).contains('0'));
    assert!(val("(socket-send 9999 \"x\")").contains("#f"));
    assert_eq!(val("(string-length (socket-recv-line 9999))"), "0");
    assert!(val("(tls-upgrade 9999 \"x\")").contains("#f"));
    assert!(val("(socket-set-timeout 9999 100)").contains("#f"));
    assert!(val("(> (string-length (socket-last-error)) 0)").contains("#t"));
    assert!(val("(tcp-accept 9999)").contains('0'));
}

// Network tests (run manually: `cargo test <name> -- --ignored`). Ignored
// by default so the suite stays offline-safe.
#[test]
#[ignore]
fn dns_resolves_real_records() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // gmail.com always has MX records; each line is "<pref> <host>".
    let mx = val(r#"(dns-resolve "gmail.com" "MX")"#);
    assert!(mx.contains("google.com"), "no gmail MX: {mx}");
    // A record is dotted-quad.
    let a = val(r#"(dns-resolve "one.one.one.one" "A")"#);
    assert!(a.contains("1.1.1.1") || a.contains("1.0.0.1"), "no A: {a}");
}

#[test]
#[ignore]
fn tls_handshake_reads_imap_greeting() {
    let (engine, _rx) = ScriptEngine::new();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    let _ = engine.eval(r#"(define tls-test-conn (tls-connect "imap.gmail.com" 993 0 0))"#);
    assert!(
        val("(> tls-test-conn 0)").contains("#t"),
        "connect failed: {}",
        val("(tls-last-error)")
    );
    let greeting = val("(tls-recv-line tls-test-conn)");
    assert!(greeting.contains("* OK"), "unexpected greeting: {greeting}");
    assert!(val("(tls-close tls-test-conn)").contains("#t"));
}

#[test]
fn base64url_to_hex_accepts_both_alphabets() {
    let (engine, _rx) = ScriptEngine::new();
    let eval = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // "abc" is 616263; round-trips through the encoder.
    assert!(eval(r#"(base64url-hex (base64url-encode "abc"))"#).contains("616263"));
    // Standard alphabet + padding + a line wrap (MIME style): 0xfb 0xff
    // encodes as "+/8=" standard, "-_8" URL-safe — both must decode.
    assert!(eval("(base64url-hex \"+/\n8=\")").contains("fbff"));
    assert!(eval(r#"(base64url-hex "-_8")"#).contains("fbff"));
    // Garbage → "".
    assert!(eval(r#"(string-length (base64url-hex "!!!"))"#).contains('0'));
}

#[test]
fn decode_charset_maps_legacy_bytes_to_utf8() {
    let (engine, _rx) = ScriptEngine::new();
    let eval = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // 0xe9 is é in both iso-8859-1 and windows-1252.
    assert!(eval(r#"(decode-charset "e9" "iso-8859-1")"#).contains('é'));
    // 0x93 is “ in windows-1252 (undefined in latin-1 proper).
    assert!(eval(r#"(decode-charset "93" "windows-1252")"#).contains('“'));
    // UTF-8 passthrough, and an unknown label falls back to UTF-8.
    assert!(eval(r#"(decode-charset "c3a9" "utf-8")"#).contains('é'));
    assert!(eval(r#"(decode-charset "c3a9" "no-such-charset")"#).contains('é'));
}

#[test]
fn read_file_strict_refuses_what_read_file_blanks() {
    // Read-modify-write callers (org capture/archive/refile, magit's
    // .gitignore) used `read-file`, which yields "" for a file it can't
    // decode — and then wrote "" + the addition over it.
    let (engine, _rx) = ScriptEngine::new();
    let dir = std::env::temp_dir().join(format!("macros-strict-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("latin1.org");
    std::fs::write(&bad, b"* caf\xe9\n").unwrap();
    let eval = |src: String| engine.eval(&src);
    let lenient = eval(format!(
        r#"(string-length (read-file "{}"))"#,
        bad.display()
    ));
    assert_eq!(lenient.unwrap().value.as_deref(), Some("0"));
    let strict = eval(format!(r#"(read-file-strict "{}")"#, bad.display()));
    assert!(strict.is_err(), "invalid UTF-8 must raise");
    // A missing file is still "" (capture into a new file), and good text reads.
    let missing = eval(format!(
        r#"(string-length (read-file-strict "{}"))"#,
        dir.join("new.org").display()
    ));
    assert_eq!(missing.unwrap().value.as_deref(), Some("0"));
    let good = dir.join("ok.org");
    std::fs::write(&good, "* ok\n").unwrap();
    let text = eval(format!(r#"(read-file-strict "{}")"#, good.display()));
    assert!(text.unwrap().value.unwrap().contains("* ok"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_hex_round_trips_binary() {
    let (engine, _rx) = ScriptEngine::new();
    let dir = std::env::temp_dir().join(format!("macros-hex-test-{}", std::process::id()));
    let path = dir.join("blob.bin");
    // Bytes that are NOT valid UTF-8 (0xff 0xfe) — read-file would mangle.
    let src = format!(
        r#"(begin (write-file-hex "{p}" "fffe0001")
                  (read-file-hex "{p}"))"#,
        p = path.display()
    );
    let got = engine.eval(&src).unwrap().value.unwrap();
    assert!(got.contains("fffe0001"), "round-trip failed: {got}");
    // Bad hex refuses to write; missing file reads as "".
    let bad = engine
        .eval(r#"(write-file-hex "/tmp/x" "zz")"#)
        .unwrap()
        .value
        .unwrap();
    assert!(
        bad.contains("#f") || bad.contains("false"),
        "bad hex wrote: {bad}"
    );
    let missing = engine
        .eval(r#"(string-length (read-file-hex "/no/such/file"))"#)
        .unwrap()
        .value
        .unwrap();
    assert!(missing.contains('0'));
    let _ = std::fs::remove_dir_all(&dir);
}

// Exercises the exact HTTP framing the `http-serve` worker thread uses
// (request-line target parse + Content-Length response), proving a real
// `ureq` client round-trips against it. The `http_serve` method itself needs
// a live GPUI Context, so this validates the transport mechanics standalone.
#[test]
fn http_serve_transport_round_trips_with_ureq() {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = "you may close this tab";

    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        // Same target extraction as the worker: 2nd token of the request line.
        let target = {
            let mut reader = BufReader::new(&conn);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            line.split_whitespace().nth(1).unwrap_or("").to_string()
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body,
        );
        conn.write_all(response.as_bytes()).unwrap();
        conn.flush().unwrap();
        target
    });

    let got = net::http_agent()
        .get(&format!(
            "http://127.0.0.1:{port}/callback?code=abc&state=xyz"
        ))
        .unwrap()
        .read_to_string()
        .unwrap();
    assert_eq!(got, body, "client did not read the fixed response body");

    let target = server.join().unwrap();
    assert_eq!(
        target, "/callback?code=abc&state=xyz",
        "request target parsed wrong (this is what on-request receives)"
    );
}

#[test]
fn single_run_evaluates_forms_top_to_bottom() {
    let (engine, _rx) = ScriptEngine::new();
    // Both forms in ONE eval, exactly as a whole-region eval would submit
    // them: the later form must see the define from the earlier form.
    let result = engine.eval("(define (foobar a b) (+ a b))\n(foobar 10 10)");
    let value = result.ok().and_then(|r| r.value);
    assert_eq!(value.as_deref(), Some("20"));
}

#[test]
fn last_sexp_only_misses_earlier_define() {
    let (engine, _rx) = ScriptEngine::new();
    // What `eval-last-sexp` (C-c C-e) actually submits: ONLY the last form.
    // foobar is never defined here, so this must error.
    let result = engine.eval("(foobar 10 10)");
    assert!(result.is_err());
}

#[test]
fn bundled_theme_scripts_load_cleanly() {
    // Themes load on demand via `load-theme` (not with the startup
    // scripts), so a bad primitive call in one — e.g. a mistyped face
    // attribute setter — would only surface at runtime without this.
    let (engine, _rx) = ScriptEngine::new();
    for name in crate::runtime::theme_names() {
        let src = crate::runtime::theme_script(&name).expect("theme script");
        if let Err(e) = engine.eval(&src) {
            panic!("theme {name} failed to load: {e}");
        }
    }
}

#[test]
fn spell_pipe_parse_converts_ispell_char_offsets_to_bytes() {
    let (engine, _rx) = ScriptEngine::new();
    // ispell offsets are CHARACTER positions counting the `^` escape
    // prefix. Against line text "café apero wrld" at buffer byte 100:
    // "wrld" has 11 chars before it (char-off 12), but "café apero " is
    // 12 BYTES (é is 2) — the overlay range must be bytes [112, 116).
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    let _ = engine.eval(
        r#"(define spell-test-rec
             (spell--pipe-parse "& wrld 46 12: weld, world"
                                (list 100 "café apero wrld" #t)))"#,
    );
    assert_eq!(val("(nth spell-test-rec 0)"), "112");
    assert_eq!(val("(nth spell-test-rec 1)"), "116");
    assert!(val("(nth spell-test-rec 2)").contains("wrld"));
    assert_eq!(val("(length (nth spell-test-rec 3))"), "2");
    assert!(val("(car (nth spell-test-rec 3))").contains("weld"));

    // `#` records (no suggestions): "# <word> <offset>".
    let _ = engine.eval(
        r##"(define spell-test-rec2
             (spell--pipe-parse "# wrld 12" (list 100 "café apero wrld" #t)))"##,
    );
    assert_eq!(val("(nth spell-test-rec2 0)"), "112");
    assert_eq!(val("(length (nth spell-test-rec2 3))"), "0");
}

#[test]
fn spell_pipe_output_reassembles_chunks_and_fires_on_final_terminator() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    // A two-line region ("helllo world\nok wrld") queued as sent lines
    // (each entry carries the check-time edit tick + buffer, here matching
    // the live snapshot so the reply counts as fresh); the checker's reply
    // arrives split at awkward chunk boundaries.
    let _ = engine
        .eval(
            r#"(set! *spell-pipe-fifo*
                 (list (list 0 "helllo world" #f (buffer-tick) (current-buffer))
                       (list 13 "ok wrld" #t (buffer-tick) (current-buffer))))"#,
        )
        .unwrap();
    let _ = engine
        .eval(r#"(spell--pipe-output "& helllo 2 1: hello, hell\n\n& wr")"#)
        .unwrap();
    let _ = engine
        .eval(r#"(spell--pipe-output "ld 1 4: world\n\n")"#)
        .unwrap();
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    // Both lines answered: errors are (0 6 helllo) and (13+3 13+7 wrld).
    assert_eq!(val("(length *spell-errors*)"), "2");
    assert_eq!(val("(car (car *spell-errors*))"), "0");
    assert_eq!(val("(nth (car *spell-errors*) 1)"), "6");
    assert_eq!(val("(car (car (cdr *spell-errors*)))"), "16");
    assert_eq!(val("(nth (car (cdr *spell-errors*)) 1)"), "20");
    // The suggestion cache picked up the `&` records' candidates.
    assert!(val(r#"(car (hash-try-get *spell-suggest-cache* "helllo"))"#).contains("hello"));
    // FIFO drained; nothing left buffered.
    assert_eq!(val("(length *spell-pipe-fifo*)"), "0");
    assert_eq!(val("(string-length *spell-pipe-buf*)"), "0");

    // Also verify real `make-process` line-by-line delivery (no trailing `\n`).
    let _ = engine
        .eval(
            r#"(set! *spell-errors* '())
               (set! *spell-pipe-fifo*
                 (list (list 0 "helllo world" #t (buffer-tick) (current-buffer))))"#,
        )
        .unwrap();
    let _ = engine
        .eval(r#"(spell--pipe-output "& helllo 2 1: hello, hell")"#)
        .unwrap();
    let _ = engine.eval(r#"(spell--pipe-output "")"#).unwrap();
    assert_eq!(val("(length *spell-errors*)"), "1");
    assert_eq!(val("(length *spell-pipe-fifo*)"), "0");
}

#[test]
fn spell_mode_toggle_round_trips_without_hanging() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    engine.set_snapshot(EditorSnapshot {
        name: "notes.org".into(),
        text: Rope::from_str("helllo wrld\nsome more text\n"),
        visible_lines: (0, 1),
        ..Default::default()
    });
    // Pin the backend so the test never probes the environment (CI has
    // neither the macOS checker nor aspell, and toggling on would
    // otherwise no-op there). The commands under test are generated by
    // pure Scheme — no OS spell call is made in this test.
    let _ = engine.eval("(set! *spell-backend* 'native)").unwrap();
    // Enabling must push the stack entry and emit one SpellCheck over the
    // visible region (the check runs even though this command's snapshot
    // still has the mode off).
    let cmds = engine.eval("(spell-mode)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "spell-mode")),
        "{cmds:?}"
    );
    let checked = cmds.iter().find_map(|c| match c {
        EditorCommand::SpellCheck { text, callback } => Some((text.clone(), callback.clone())),
        _ => None,
    });
    let (text, callback) = checked.expect("spell-mode should queue a check");
    assert_eq!(text, "helllo wrld\nsome more text\n");
    // Feed the reply back exactly as the editor handler would; the
    // callback must paint squiggles at the absolute byte ranges.
    let cmds = engine.call_action(&callback, Some("0\t6\thelllo\n7\t11\twrld"));
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { start: 7, end: 11, face } if face == "spell-error"
        )),
        "expected squiggle overlays, got {cmds:?}"
    );
    // The stack is the truth: with the enable applied (as the editor
    // publishes it in the next snapshot), toggling off pops the entry and
    // clears the squiggles.
    engine.set_snapshot(EditorSnapshot {
        name: "notes.org".into(),
        text: Rope::from_str("helllo wrld\nsome more text\n"),
        visible_lines: (0, 1),
        minor_modes: "spell-mode".into(),
        ..Default::default()
    });
    let cmds = engine.eval("(spell-mode)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ClearOverlayFacesMatching(f) if f == "spell-error")
        )
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::DisableMinorMode(n) if n == "spell-mode")),
        "{cmds:?}"
    );
}

/// Spell replies guard their squiggle batch with the buffer name + edit
/// tick captured when the text was SENT for checking (threaded through the
/// reply FIFO), mirroring `org_fontify_batch_is_guarded`: a reply landing
/// on an unchanged buffer paints behind a `GuardBufferUnchanged`; one that
/// arrives after an edit paints nothing and reschedules the check instead
/// of caching squiggles at shifted offsets.
#[test]
fn spell_result_batches_are_guarded() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    // `on` = spell-mode is on the buffer's stack (the editor applied the
    // enable and published it).
    let snapshot = |tick: u64, on: bool| EditorSnapshot {
        name: "notes.org".into(),
        tick,
        text: Rope::from_str("helllo wrld\nsome more text\n"),
        visible_lines: (0, 1),
        minor_modes: if on { "spell-mode" } else { "" }.into(),
        ..Default::default()
    };
    engine.set_snapshot(snapshot(5, false));
    let _ = engine.eval("(set! *spell-backend* 'native)").unwrap();
    // Enabling runs the first check: the FIFO records (start tick buffer).
    engine.eval("(spell-mode)").unwrap();
    engine.set_snapshot(snapshot(5, true));
    // Reply with the buffer untouched (tick still 5): the batch opens with
    // the check-time guard, then paints — so an edit racing the batch's
    // application still drops it in the editor.
    let cmds = engine
        .eval(r#"(spell--native-apply "0\t6\thelllo\n")"#)
        .unwrap()
        .commands;
    assert!(
        matches!(
            cmds.first(),
            Some(EditorCommand::GuardBufferUnchanged { name, tick: 5, on_stale })
                if name == "notes.org" && on_stale == "spell--schedule"
        ),
        "a fresh reply must open with the check-time guard: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { start: 0, end: 6, face } if face == "spell-error"
        )),
        "a fresh reply should paint the squiggle: {cmds:?}"
    );
    // Second check pass (FIFO entry captured at tick 5), then an edit
    // before the reply arrives (tick 6): stale — nothing painted or
    // cleared, just a rescheduled check.
    engine.eval("(spell--check-now)").unwrap();
    engine.set_snapshot(snapshot(6, true));
    let cmds = engine
        .eval(r#"(spell--native-apply "0\t6\thelllo\n")"#)
        .unwrap()
        .commands;
    assert!(
        !cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { .. }
                | EditorCommand::ClearOverlayFacesMatching(_)
                | EditorCommand::GuardBufferUnchanged { .. }
        )),
        "a stale reply must not touch overlays: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::RunWithTimer { .. })),
        "a stale reply should reschedule the check: {cmds:?}"
    );
}

#[test]
fn spell_grammar_rows_paint_squiggles_and_answer_context_menu_queries() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    engine.set_snapshot(EditorSnapshot {
        name: "draft.md".into(),
        tick: 3,
        text: Rope::from_str("helllo a apple\n"),
        visible_lines: (0, 0),
        minor_modes: "".into(),
        ..Default::default()
    });
    let _ = engine.eval("(set! *spell-backend* 'native)").unwrap();
    engine.eval("(spell-mode)").unwrap();
    engine.set_snapshot(EditorSnapshot {
        name: "draft.md".into(),
        tick: 3,
        text: Rope::from_str("helllo a apple\n"),
        visible_lines: (0, 0),
        minor_modes: "spell-mode".into(),
        ..Default::default()
    });

    // Feed both a spelling row and a grammar row.
    let cmds = engine
        .eval(
            r#"(spell--native-apply "0\t6\thelllo\n7\t14\ta apple\tgrammar\tUse 'an'\tan apple\tthe apple")"#,
        )
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { start: 0, end: 6, face } if face == "spell-error"
        )),
        "expected spell-error overlay: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { start: 7, end: 14, face } if face == "grammar-error"
        )),
        "expected grammar-error overlay: {cmds:?}"
    );

    // Querying the context menu on the grammar squiggle emits ContextMenuSetProse directly.
    let cmds = engine
        .eval(r#"(spell--context-menu-query 42 #t 7 14 "a apple")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::ContextMenuSetProse(args)
                if args.seq == 42
                    && args.kind == "grammar"
                    && args.start == 7
                    && args.end == 14
                    && args.description == "Use 'an'"
                    && args.suggestions == vec!["an apple".to_string(), "the apple".to_string()]
        )),
        "expected grammar context menu payload: {cmds:?}"
    );

    // Ignoring the grammar phrase removes it and clears its overlay on repaint.
    let cmds = engine
        .eval(r#"(spell--ignore-grammar "a apple")"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::ClearOverlayFacesMatching(f) if f == "grammar-error"
        )),
        "expected grammar-error clear: {cmds:?}"
    );
    assert!(
        !cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { face, .. } if face == "grammar-error"
        )),
        "ignored grammar phrase must not repaint: {cmds:?}"
    );
}

#[test]
fn spell_prog_mode_checks_only_comments_and_skips_grammar() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let code = "fn wrld_ident() {\n    // mispelled `foo_bar` wrld\n    let zzq = 1;\n}\n";
    let rope = Rope::from_str(code);
    let tree = highlights::parse_tree("rust", code);
    engine.set_snapshot(EditorSnapshot {
        name: "lib.rs".into(),
        language: "rust".into(),
        major_mode: "rust".into(),
        tick: 1,
        text: rope.clone(),
        tree: tree.clone(),
        visible_lines: (0, 3),
        minor_modes: "".into(),
        ..Default::default()
    });
    let _ = engine.eval("(set! *spell-backend* 'native)").unwrap();

    // Enabling `spell-prog-mode` pushes `spell-prog-mode` and sends ONLY
    // comment-masked text (preserving exact byte offsets, masking code & backticks).
    let cmds = engine.eval("(spell-prog-mode)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "spell-prog-mode")),
        "{cmds:?}"
    );
    let (text, callback) = cmds
        .iter()
        .find_map(|c| match c {
            EditorCommand::SpellCheck { text, callback } => Some((text.clone(), callback.clone())),
            _ => None,
        })
        .expect("spell-prog-mode should queue a comment-masked check");
    assert_eq!(text.len(), code.len());
    assert!(
        !text.contains("wrld_ident"),
        "code must be masked: {text:?}"
    );
    assert!(
        !text.contains("foo_bar"),
        "backtick code must be masked: {text:?}"
    );
    assert!(!text.contains("zzq"), "code must be masked: {text:?}");
    assert_eq!(text.find("mispelled"), code.find("mispelled"));
    assert_eq!(text.find("wrld"), code.rfind("wrld"));

    // Reply containing both a spelling error and a grammar error: `spell-prog-mode`
    // paints the spelling error at exact byte offsets and suppresses grammar squiggles.
    engine.set_snapshot(EditorSnapshot {
        name: "lib.rs".into(),
        language: "rust".into(),
        major_mode: "rust".into(),
        tick: 1,
        text: rope,
        tree,
        visible_lines: (0, 3),
        minor_modes: "spell-prog-mode".into(),
        ..Default::default()
    });
    let mis_start = code.find("mispelled").unwrap();
    let mis_end = mis_start + "mispelled".len();
    let payload = format!(
        "{mis_start}\t{mis_end}\tmispelled\n{mis_start}\t{mis_end}\tmispelled\tgrammar\tFragment\tFix"
    );
    let cmds = engine.call_action(&callback, Some(&payload));
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { start, end, face }
                if *start == mis_start && *end == mis_end && face == "spell-error"
        )),
        "expected spell-error at exact comment byte offset: {cmds:?}"
    );
    assert!(
        !cmds.iter().any(|c| matches!(
            c,
            EditorCommand::OverlayFace { face, .. } if face == "grammar-error"
        )),
        "spell-prog-mode must suppress grammar squiggles: {cmds:?}"
    );

    // When the visible region has no comments at all, `spell-prog-mode` skips
    // calling the spell checker and clears stale overlays.
    let no_comments = "fn clean() { let x = 1; }\n";
    let nc_rope = Rope::from_str(no_comments);
    let nc_tree = highlights::parse_tree("rust", no_comments);
    engine.set_snapshot(EditorSnapshot {
        name: "lib.rs".into(),
        language: "rust".into(),
        major_mode: "rust".into(),
        tick: 2,
        text: nc_rope,
        tree: nc_tree,
        visible_lines: (0, 0),
        minor_modes: "spell-prog-mode".into(),
        ..Default::default()
    });
    let cmds = engine.eval("(spell--check-now)").unwrap().commands;
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EditorCommand::SpellCheck { .. })),
        "no comments visible should skip SpellCheck: {cmds:?}"
    );
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::ClearOverlayFacesMatching(f) if f == "spell-error")
        )
    );
}

#[test]
fn spell_auto_enable_defaults_for_prose_and_code_files() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let _ = engine.eval("(set! *spell-backend* 'native)").unwrap();

    // Prose files (.org, .md, .txt, .MD) and prose major modes (including
    // fileless org-mode buffers like `*scratch*`) auto-enable full `spell-mode`
    // silently.
    for (name, path, major, lang) in [
        ("notes.org", "/tmp/notes.org", "org-mode", ""),
        ("*scratch*", "", "org-mode", ""),
        ("README.MD", "/tmp/README.MD", "markdown", "markdown"),
        ("notes", "", "markdown-mode", ""),
        ("draft.txt", "/tmp/draft.txt", "fundamental", ""),
        ("guide.rst", "/tmp/guide.rst", "fundamental", ""),
    ] {
        engine.set_snapshot(EditorSnapshot {
            name: name.into(),
            path: path.into(),
            major_mode: major.into(),
            language: lang.into(),
            text: Rope::from_str("hello world\n"),
            visible_lines: (0, 0),
            ..Default::default()
        });
        let cmds = engine.eval("(spell--maybe-auto-enable)").unwrap().commands;
        assert!(
            cmds.iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "spell-mode")),
            "{name} ({major}) should auto-enable spell-mode: {cmds:?}"
        );
        assert!(
            !cmds.iter().any(|c| matches!(c, EditorCommand::Message(_))),
            "auto-enable must not overwrite Visiting status: {cmds:?}"
        );
    }

    // Code files with a Tree-sitter grammar auto-enable `spell-prog-mode` silently.
    let rs = "// hello\nfn main() {}\n";
    let rs_rope = Rope::from_str(rs);
    let rs_tree = highlights::parse_tree("rust", rs);
    engine.set_snapshot(EditorSnapshot {
        name: "main.rs".into(),
        path: "/tmp/main.rs".into(),
        major_mode: "rust".into(),
        language: "rust".into(),
        text: rs_rope,
        tree: rs_tree,
        visible_lines: (0, 1),
        ..Default::default()
    });
    let cmds = engine.eval("(spell--maybe-auto-enable)").unwrap().commands;
    assert!(
        cmds.iter()
            .any(|c| matches!(c, EditorCommand::EnableMinorMode(n) if n == "spell-prog-mode")),
        "main.rs should auto-enable spell-prog-mode: {cmds:?}"
    );

    // JSON and hex/grid/term buffers do not auto-enable either spell mode.
    for (name, major, lang) in [
        ("data.json", "json", "json"),
        ("bin.txt", "hex", ""),
        ("sheet.csv", "grid", ""),
        ("*terminal*", "term", ""),
    ] {
        engine.set_snapshot(EditorSnapshot {
            name: name.into(),
            path: format!("/tmp/{name}"),
            major_mode: major.into(),
            language: lang.into(),
            text: Rope::from_str("{}\n"),
            visible_lines: (0, 0),
            ..Default::default()
        });
        let cmds = engine.eval("(spell--maybe-auto-enable)").unwrap().commands;
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, EditorCommand::EnableMinorMode(_))),
            "{name} ({major}) should not auto-enable spell checking: {cmds:?}"
        );
    }

    // Users can opt out of either auto-enable independently.
    let _ = engine
        .eval("(spell-auto-enable '()) (spell-auto-prog #f)")
        .unwrap();
    engine.set_snapshot(EditorSnapshot {
        name: "notes.org".into(),
        path: "/tmp/notes.org".into(),
        major_mode: "org".into(),
        text: Rope::from_str("hello\n"),
        visible_lines: (0, 0),
        ..Default::default()
    });
    let cmds = engine.eval("(spell--maybe-auto-enable)").unwrap().commands;
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, EditorCommand::EnableMinorMode(_))),
        "opting out must disable auto-enable: {cmds:?}"
    );
}

#[test]
fn spell_corrections_open_a_helm_session_with_actions() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let cmds = engine
        .eval(r#"(spell--offer-corrections "helllo" 5 11 '("hello" "he'll"))"#)
        .unwrap()
        .commands;
    let sources = match cmds.as_slice() {
        [EditorCommand::Helm(sources)] => sources,
        other => panic!("expected a Helm session, got {other:?}"),
    };
    assert_eq!(sources[0].name, "Corrections: helllo");
    assert!(matches!(
        &sources[0].candidates,
        HelmCandidates::Static(c) if c.len() == 2
    ));
    // Default action replaces the misspelled range with the selection.
    let (label, action) = &sources[0].actions[0];
    assert_eq!(label, "Replace");
    let cmds = engine.call_action(action, Some("hello"));
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            EditorCommand::ReplaceRegion { start: 5, end: 11, text } if text == "hello"
        )),
        "expected the replacement edit, got {cmds:?}"
    );
    // M-a extras: learn / ignore the ORIGINAL word.
    assert_eq!(sources[0].actions.len(), 3);
    assert!(sources[0].actions[1].0.contains("dictionary"));
    assert!(sources[0].actions[2].0.contains("Ignore"));
}

#[test]
fn spell_error_navigation_walks_cached_ranges() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("a startup script failed to load");
    }
    let _ = engine.eval(
        r#"(begin
             (spell--set-errors '((5 10 "aa") (20 25 "bb")))
             (set! *spell-errors-buffer* (current-buffer)))"#,
    );
    let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
    assert_eq!(val("(car (spell--error-after 10))"), "20");
    assert_eq!(val("(car (spell--error-before 15))"), "5");
    assert_eq!(val("(car (spell--error-at 7))"), "5");
    assert_eq!(val("(spell--error-after 20)"), "#f");
    assert_eq!(val("(spell--error-at 12)"), "#f");
}

#[test]
fn helm_parses_sources_from_scheme() {
    let (engine, _rx) = ScriptEngine::new();
    let result = engine
        .eval(r#"(helm (list (list "Files" (list "a.txt" "b.txt") "open-file")))"#)
        .unwrap();
    match result.commands.as_slice() {
        [EditorCommand::Helm(sources)] => {
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].name, "Files");
            assert!(matches!(
                &sources[0].candidates,
                HelmCandidates::Static(c)
                    if c == &[("a.txt".to_string(), None), ("b.txt".to_string(), None)]
            ));
            assert_eq!(
                sources[0].actions,
                [("default".to_string(), "open-file".to_string())]
            );
        }
        other => panic!("expected one Helm command, got {other:?}"),
    }
}

#[test]
fn helm_parses_dynamic_source_and_multiple_actions() {
    let (engine, _rx) = ScriptEngine::new();
    // Candidates as a function name (dynamic); actions as a (label fn) list.
    let result = engine
        .eval(
            r#"(helm (list (list "Files" "list-them"
                   (list (list "open" "open-file") (list "delete" "rm-file")))))"#,
        )
        .unwrap();
    match result.commands.as_slice() {
        [EditorCommand::Helm(sources)] => {
            assert!(matches!(
                &sources[0].candidates,
                HelmCandidates::Dynamic(f) if f == "list-them"
            ));
            assert_eq!(
                sources[0].actions,
                [
                    ("open".to_string(), "open-file".to_string()),
                    ("delete".to_string(), "rm-file".to_string()),
                ]
            );
        }
        other => panic!("expected one Helm command, got {other:?}"),
    }
}

#[test]
fn fuzzy_rank_orders_and_filters() {
    let cands = vec![
        "foo/bar.rs".to_string(),
        "fxxxbxxxr.rs".to_string(),
        "unrelated.txt".to_string(),
    ];
    // Subsequence matches only; the non-match is dropped, tighter ranks first.
    let ranked = fuzzy_rank("fbr", &cands);
    assert_eq!(ranked.first().map(String::as_str), Some("foo/bar.rs"));
    assert!(!ranked.iter().any(|c| c == "unrelated.txt"));
    // Empty pattern is identity (order preserved).
    assert_eq!(fuzzy_rank("", &cands), cands);
}

#[test]
fn helm_parses_raw_dynamic_source() {
    let (engine, _rx) = ScriptEngine::new();
    // `(raw "fn")` candidates form → a self-filtered dynamic source.
    let result = engine
        .eval(r#"(helm (list (list "Files" (list 'raw "my-filter") "open-file")))"#)
        .unwrap();
    match result.commands.as_slice() {
        [EditorCommand::Helm(sources)] => assert!(matches!(
            &sources[0].candidates,
            HelmCandidates::DynamicRaw(f) if f == "my-filter"
        )),
        other => panic!("expected one Helm command, got {other:?}"),
    }
}

#[test]
fn helm_raw_marker_does_not_capture_string_candidates() {
    let (engine, _rx) = ScriptEngine::new();
    // A static list whose first entry is the *string* "raw" stays static —
    // only a leading `raw` symbol marks a self-filtered source.
    let result = engine
        .eval(r#"(helm (list (list "S" (list "raw" "cooked") "open-file")))"#)
        .unwrap();
    match result.commands.as_slice() {
        [EditorCommand::Helm(sources)] => assert!(matches!(
            &sources[0].candidates,
            HelmCandidates::Static(c)
                if c == &[("raw".to_string(), None), ("cooked".to_string(), None)]
        )),
        other => panic!("expected one Helm command, got {other:?}"),
    }
}

#[test]
fn add_and_remove_hook_parse() {
    let (engine, _rx) = ScriptEngine::new();
    let added = engine.eval(r#"(add-hook "steel" "enable-lsp")"#).unwrap();
    assert!(matches!(
        added.commands.as_slice(),
        [EditorCommand::AddHook(m, f)] if m == "steel" && f == "enable-lsp"
    ));
    let removed = engine
        .eval(r#"(remove-hook "steel" "enable-lsp")"#)
        .unwrap();
    assert!(matches!(
        removed.commands.as_slice(),
        [EditorCommand::RemoveHook(m, f)] if m == "steel" && f == "enable-lsp"
    ));
    // The Emacs idiom keeps working: a QUOTED-SYMBOL hook name
    // (`(add-hook 'foo-mode-hook 'fn)`) coerces into the string-keyed
    // registry — `<mode>-hook` is the documented public spelling.
    let emacs_idiom = engine
        .eval(r#"(add-hook 'foo-mode-hook 'my-setup)"#)
        .unwrap();
    assert!(matches!(
        emacs_idiom.commands.as_slice(),
        [EditorCommand::AddHook(m, f)] if m == "foo-mode-hook" && f == "my-setup"
    ));
}

/// With core.scm loaded, `add-hook` accepts a 'symbol and a procedure (not
/// just a "name" string), mirroring `bind-key`. A symbol defers to its name;
/// a lambda is stashed behind a generated, callable global stub.
#[test]
fn add_hook_accepts_symbol_and_lambda() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    engine
        .eval(include_str!("../../../scheme/hooks.scm"))
        .expect("hooks.scm");

    // A 'symbol resolves to its bare name — same registration a string makes.
    let sym = engine.eval(r#"(add-hook "rust" 'my-setup)"#).unwrap();
    assert!(
        matches!(
            sym.commands.as_slice(),
            [EditorCommand::AddHook(m, f)] if m == "rust" && f == "my-setup"
        ),
        "symbol hook should register by name: {:?}",
        sym.commands
    );

    // A lambda registers under a generated stub name (it can't be a bare
    // identifier the editor calls otherwise).
    let lam = engine
        .eval(r#"(begin (define *probe* 0) (add-hook "rust" (lambda () (set! *probe* 42))))"#)
        .unwrap();
    let stub = match lam.commands.as_slice() {
        [EditorCommand::AddHook(m, f)] if m == "rust" => {
            assert!(f.starts_with("hook-fn-"), "lambda stub name was {f:?}");
            f.clone()
        }
        other => panic!("lambda hook should enqueue one AddHook: {other:?}"),
    };
    // The stub is a real global: calling it (how the editor invokes a hook by
    // name) runs the original closure.
    engine.eval(&format!("({stub})")).unwrap();
    assert_eq!(
        engine.eval("*probe*").unwrap().value.as_deref(),
        Some("42"),
        "calling the generated stub should run the lambda"
    );
}

/// `run-hooks` fires each hook in order — one RunHook per argument, and
/// 'symbol arguments resolve to their names like `add-hook` accepts.
#[test]
fn run_hooks_fires_each_in_order() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    engine
        .eval(include_str!("../../../scheme/hooks.scm"))
        .expect("hooks.scm");
    let out = engine
        .eval(r#"(run-hooks "find-file-hook" 'after-save-hook "bookmark-save-hook")"#)
        .unwrap();
    let hooks: Vec<String> = out
        .commands
        .iter()
        .filter_map(|c| match c {
            EditorCommand::RunHook(h) => Some(h.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        hooks,
        ["find-file-hook", "after-save-hook", "bookmark-save-hook"],
        "one RunHook per hook, in order: {:?}",
        out.commands
    );
    // Zero arguments: no commands at all.
    assert!(engine.eval("(run-hooks)").unwrap().commands.is_empty());
}

/// `register-command` / `define-command` accept the canonical 'symbol form
/// (strings still work), and `define-key` binds a 'symbol command by name.
#[test]
fn command_registration_accepts_symbols() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");

    // register-command with a 'symbol stores the bare name string.
    engine.eval("(register-command 'foo-cmd)").unwrap();
    assert_eq!(
        engine
            .eval(r#"(if (member "foo-cmd" *interactive-commands*) 1 0)"#)
            .unwrap()
            .value
            .as_deref(),
        Some("1"),
        "register-command should accept a 'symbol"
    );

    // define-command defines the function AND registers its name.
    let ran = engine
        .eval("(begin (define-command (bar-cmd) 99) (bar-cmd))")
        .unwrap();
    assert_eq!(ran.value.as_deref(), Some("99"), "define-command body runs");
    assert_eq!(
        engine
            .eval(r#"(if (member "bar-cmd" *interactive-commands*) 1 0)"#)
            .unwrap()
            .value
            .as_deref(),
        Some("1"),
        "define-command should register the name"
    );
    let mirrored = engine.registered_commands();
    assert!(
        mirrored.iter().any(|c| c == "foo-cmd") && mirrored.iter().any(|c| c == "bar-cmd"),
        "registered_commands() should mirror Scheme commands to Rust, got {mirrored:?}"
    );

    // define-key resolves a 'symbol command to its bare name.
    let bound = engine
        .eval(r#"(define-key "fundamental" "ctrl-x z" 'my-cmd)"#)
        .unwrap();
    assert!(
        matches!(
            bound.commands.as_slice(),
            [EditorCommand::DefineKey(m, c, cmd)]
                if m == "fundamental" && c == "ctrl-x z" && cmd == "my-cmd"
        ),
        "define-key should bind a 'symbol by name: {:?}",
        bound.commands
    );
}

/// Language servers are opt-in: loading the full bundled runtime configures
/// only the built-in (in-process) Scheme servers — no external server is
/// wired up until the user declares one in their init.scm.
#[test]
fn language_servers_are_opt_in_by_default() {
    let (engine, _rx) = ScriptEngine::new();
    let mut configured: Vec<String> = Vec::new();
    for src in crate::runtime::startup_scripts() {
        let out = engine.eval(src).expect("a startup script failed to load");
        for c in out.commands {
            if let EditorCommand::Lsp(LspCmd::SetServer(lang, ..)) = c {
                configured.push(lang);
            }
        }
    }
    // The built-in Scheme servers stay on (no binary, power config editing).
    assert!(
        configured.iter().any(|l| l == "macros-scheme"),
        "built-in macros-scheme server should be configured: {configured:?}"
    );
    // No external language server is configured out of the box.
    for ext in [
        "rust",
        "go",
        "c",
        "cpp",
        "typescript",
        "javascript",
        "python",
    ] {
        assert!(
            !configured.iter().any(|l| l == ext),
            "{ext} should NOT be configured by default (servers are opt-in): {configured:?}"
        );
    }
}

#[test]
fn isearch_commands_dispatch() {
    let (engine, _rx) = ScriptEngine::new();
    assert!(matches!(
        engine
            .eval("(isearch-forward)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::IsearchForward]
    ));
    assert!(matches!(
        engine
            .eval("(isearch-backward)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::IsearchBackward]
    ));
}

#[test]
fn tutorial_loads_and_opens() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    // The whole tutorial buffer text must parse as a Steel string literal.
    engine
        .eval(include_str!("../../../scheme/tutorial.scm"))
        .expect("tutorial.scm");
    // help-with-tutorial should build the *TUTORIAL* buffer and move point.
    let cmds = engine.eval("(help-with-tutorial)").unwrap().commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::AppendToBuffer { name, .. } if name == "*TUTORIAL*")
        ),
        "help-with-tutorial should append to *TUTORIAL*: {cmds:?}"
    );
}

#[test]
fn version_command_echoes_package_version() {
    let (engine, _rx) = ScriptEngine::new();
    // The `version` command's body (help.scm) over the `macros-version`
    // builtin echoes "Macros <pkg-version>" via the message command.
    let expected = format!("Macros {}", env!("CARGO_PKG_VERSION"));
    assert!(
        matches!(
            engine
                .eval(r#"(message (string-append "Macros " (macros-version)))"#)
                .unwrap()
                .commands
                .as_slice(),
            [EditorCommand::Message(m)] if *m == expected
        ),
        "version should echo {expected:?}"
    );
}

#[test]
fn eval_collecting_keeps_commands_before_a_runtime_error() {
    let (engine, _rx) = ScriptEngine::new();
    // A *runtime* error in a later form must NOT discard the commands that
    // already ran — otherwise a bad call near the bottom of init.scm would
    // drop the `(evil-mode)` near the top, leaving the user in plain
    // (non-modal) editing. (Steel compiles the whole file first, so
    // compile-time errors — unbound symbols, syntax — still abort everything;
    // that's inherent and can't be salvaged here.)
    let (commands, error) = engine.eval_collecting("(evil-mode) (car '())");
    assert!(
        matches!(commands.as_slice(), [EditorCommand::EvilMode]),
        "got {commands:?}"
    );
    assert!(error.is_some(), "car of '() should surface a runtime error");
    // A clean program reports no error and still returns its commands.
    let (ok_cmds, ok_err) = engine.eval_collecting("(evil-mode)");
    assert!(matches!(ok_cmds.as_slice(), [EditorCommand::EvilMode]));
    assert!(ok_err.is_none());
}

#[test]
fn negative_offsets_never_reach_the_editor() {
    // Steel wraps a negative int converted to `usize` (-1 → usize::MAX),
    // which the editor then clamped to the buffer END — `(delete-region -5
    // 2)` deleted from 2 to the end. Position primitives clamp negatives
    // to 0 at the boundary instead.
    let (engine, _rx) = ScriptEngine::new();
    let (commands, error) = engine.eval_collecting(
        "(goto-char -1) (delete-region -5 2) (replace-region 0 -1 \"x\") \
         (insert-at -1 \"x\") (set-region -1 3) (select-to -2)",
    );
    assert!(error.is_none(), "{error:?}");
    assert!(
        matches!(
            commands.as_slice(),
            [
                EditorCommand::GotoChar(0),
                EditorCommand::DeleteRegion { start: 0, end: 2 },
                EditorCommand::ReplaceRegion {
                    start: 0,
                    end: 0,
                    ..
                },
                EditorCommand::InsertAt { pos: 0, .. },
                EditorCommand::SetRegion { start: 0, end: 3 },
                EditorCommand::SelectTo(0),
            ]
        ),
        "got {commands:?}"
    );
    // Pure reads clamp the same way (no snapshot published → empty text).
    assert_eq!(
        engine
            .eval("(buffer-substring -3 2)")
            .unwrap()
            .value
            .as_deref(),
        Some("\"\"")
    );
    assert_eq!(
        engine
            .eval("(grapheme-backward -1)")
            .unwrap()
            .value
            .as_deref(),
        Some("0")
    );
}

#[test]
fn buffer_list_bridge_and_helm_buffers_app() {
    let (engine, _rx) = ScriptEngine::new();
    engine.set_buffer_names(vec!["*scratch*".to_string(), "main.scm".to_string()]);

    // Scheme can read the live buffer list.
    assert_eq!(
        engine
            .eval("(length (buffer-names))")
            .unwrap()
            .value
            .as_deref(),
        Some("2")
    );

    // `switch-to-buffer` is a command taking the chosen name.
    let switched = engine.eval(r#"(switch-to-buffer "main.scm")"#).unwrap();
    assert!(matches!(
        switched.commands.as_slice(),
        [EditorCommand::SwitchToBufferNamed(n)] if n == "main.scm"
    ));

    // The whole `helm-buffers` app (verbatim from helm.scm) composes the two
    // primitives into a Helm session — fully in Scheme.
    engine
        .eval(
            r#"(define (helm-buffers)
                 (helm (list (list "Buffers" (buffer-names) "switch-to-buffer"))))"#,
        )
        .unwrap();
    match engine.eval("(helm-buffers)").unwrap().commands.as_slice() {
        [EditorCommand::Helm(sources)] => {
            assert_eq!(sources[0].name, "Buffers");
            assert!(matches!(
                &sources[0].candidates,
                HelmCandidates::Static(c)
                    if c == &[("*scratch*".to_string(), None), ("main.scm".to_string(), None)]
            ));
            assert_eq!(
                sources[0].actions,
                [("default".to_string(), "switch-to-buffer".to_string())]
            );
        }
        other => panic!("expected one Helm command, got {other:?}"),
    }
}

#[test]
fn buffer_file_name_of_bridge() {
    let (engine, _rx) = ScriptEngine::new();
    engine.set_buffer_paths(HashMap::from([(
        "main.rs".to_string(),
        "/proj/src/main.rs".to_string(),
    )]));

    // A file-visiting buffer resolves to its absolute path.
    assert_eq!(
        engine
            .eval(r#"(buffer-file-name-of "main.rs")"#)
            .unwrap()
            .value
            .as_deref(),
        Some(r#""/proj/src/main.rs""#)
    );
    // An unknown / fileless buffer yields the empty string.
    assert_eq!(
        engine
            .eval(r#"(buffer-file-name-of "*scratch*")"#)
            .unwrap()
            .value
            .as_deref(),
        Some(r#""""#)
    );
}

#[test]
fn call_action_runs_named_function_with_candidate() {
    let (engine, _rx) = ScriptEngine::new();
    // An action is just a named Steel function taking the chosen candidate.
    engine.eval("(define (act x) (message x))").unwrap();
    let commands = engine.call_action("act", Some("chosen"));
    assert!(matches!(commands.as_slice(), [EditorCommand::Message(m)] if m == "chosen"));
}

#[test]
fn dispatch_delivers_outcome_off_thread() {
    use futures::StreamExt as _;
    let (engine, mut outcomes) = ScriptEngine::new();
    // Async dispatch: the engine runs on its thread and the outcome arrives
    // on the channel the editor drains (no UI-thread blocking).
    engine.dispatch(r#"(message "hi")"#, false);
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Commands { commands, message } => {
            assert!(matches!(commands.as_slice(), [EditorCommand::Message(m)] if m == "hi"));
            assert!(message.is_none());
        }
        _ => panic!("expected Commands"),
    }

    // Interactive dispatch carries the formatted value as the echo message.
    engine.dispatch("(+ 1 2)", true);
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Commands { message, .. } => assert_eq!(message.as_deref(), Some("=> 3")),
        _ => panic!("expected Commands"),
    }
}

#[test]
fn dynamic_candidates_dispatch() {
    use futures::StreamExt as _;
    let (engine, mut outcomes) = ScriptEngine::new();
    engine
        .eval(r#"(define (cands p) (list (string-append p "x") "static"))"#)
        .unwrap();
    engine.dispatch_candidates(2, 7, "cands", "pre");
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Candidates {
            source,
            query_id,
            candidates,
        } => {
            assert_eq!(source, 2);
            assert_eq!(query_id, 7);
            assert_eq!(
                candidates,
                vec![("prex".to_string(), None), ("static".to_string(), None)]
            );
        }
        _ => panic!("expected Candidates"),
    }
}

#[test]
fn dynamic_candidates_carry_annotations() {
    use futures::StreamExt as _;
    let (engine, mut outcomes) = ScriptEngine::new();
    // A candidate may be a bare string or a (candidate annotation) pair.
    engine
        .eval(r#"(define (cands p) (list (list "switch-to-buffer" "C-x b") "plain"))"#)
        .unwrap();
    engine.dispatch_candidates(0, 1, "cands", "");
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Candidates { candidates, .. } => {
            assert_eq!(
                candidates,
                vec![
                    ("switch-to-buffer".to_string(), Some("C-x b".to_string())),
                    ("plain".to_string(), None),
                ]
            );
        }
        _ => panic!("expected Candidates"),
    }
}

#[test]
fn capf_dispatch_returns_items_and_range() {
    use futures::StreamExt as _;
    let (engine, mut outcomes) = ScriptEngine::new();
    // A CAPF returning (start end candidate-list), candidates with annotations.
    engine
        .eval(
            r#"(define (my-capf prefix)
                 (list 3 7 (list (list "lambda" "kw") "let")))"#,
        )
        .unwrap();
    engine.dispatch_capf(vec!["my-capf".to_string()], "le", 3, 7);
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Capf { start, end, items } => {
            assert_eq!((start, end), (3, 7));
            assert_eq!(
                items,
                vec![
                    ("lambda".to_string(), Some("kw".to_string())),
                    ("let".to_string(), None),
                ]
            );
        }
        _ => panic!("expected Capf"),
    }
}

#[test]
fn capf_falls_through_to_next_function() {
    use futures::StreamExt as _;
    let (engine, mut outcomes) = ScriptEngine::new();
    // The first CAPF declines (empty); the second supplies a flat list and
    // keeps the default byte range.
    engine.eval(r"(define (capf-a prefix) '())").unwrap();
    engine
        .eval(r#"(define (capf-b prefix) (list "alpha" "beta"))"#)
        .unwrap();
    engine.dispatch_capf(vec!["capf-a".to_string(), "capf-b".to_string()], "a", 2, 5);
    match futures::executor::block_on(outcomes.next()).unwrap() {
        ScriptOutcome::Capf { start, end, items } => {
            assert_eq!((start, end), (2, 5));
            assert_eq!(
                items,
                vec![("alpha".to_string(), None), ("beta".to_string(), None)]
            );
        }
        _ => panic!("expected Capf"),
    }
}

#[test]
fn builtin_fast_path_recognises_nullary_calls() {
    let (engine, _outcomes) = ScriptEngine::new();
    assert!(matches!(
        engine.builtins_for("(forward-char)").as_deref(),
        Some([EditorCommand::ForwardChar])
    ));
    assert!(matches!(
        engine.builtins_for("  (undo)  ").as_deref(),
        Some([EditorCommand::Undo])
    ));
    // A sequence of bare builtins is fast-pathed in order.
    assert!(matches!(
        engine.builtins_for("(forward-char) (undo)").as_deref(),
        Some([EditorCommand::ForwardChar, EditorCommand::Undo])
    ));
    // User functions / argument calls are NOT fast-pathed (go to the thread).
    assert!(engine.builtins_for("(my-fn)").is_none());
    assert!(engine.builtins_for(r#"(insert "x")"#).is_none());
    // A non-builtin anywhere in the sequence drops the whole thing.
    assert!(engine.builtins_for("(forward-char) (my-fn)").is_none());
    assert!(engine.builtins_for("").is_none());
}

#[test]
fn eval_returns_value_and_commands() {
    let (engine, _rx) = ScriptEngine::new();

    // A pure expression yields a printable value, no commands.
    let result = engine.eval("(+ 1 2)").unwrap();
    assert_eq!(result.value.as_deref(), Some("3"));
    assert!(result.commands.is_empty());

    // A command call enqueues it and yields a void (no) value.
    let result = engine.eval(r#"(message "hi")"#).unwrap();
    assert!(matches!(result.commands.as_slice(), [EditorCommand::Message(m)] if m == "hi"));
    assert_eq!(result.value, None);
}

#[test]
fn set_auto_update_maps_to_option() {
    let (engine, _rx) = ScriptEngine::new();
    // Mirrors the bundled `set-auto-update` in core.scm: a thin wrapper that
    // flips the "auto-update" option (now passed as a native boolean).
    use crate::settings::OptionValue;
    let def = r#"(define (set-auto-update enable)
                   (set-option "auto-update" enable))"#;

    let result = engine.eval(&format!("{def} (set-auto-update #f)")).unwrap();
    assert!(matches!(
        result.commands.as_slice(),
        [EditorCommand::SetOption(k, v)] if k == "auto-update" && matches!(v, OptionValue::Bool(false))
    ));

    let result = engine.eval(&format!("{def} (set-auto-update #t)")).unwrap();
    assert!(matches!(
        result.commands.as_slice(),
        [EditorCommand::SetOption(k, v)] if k == "auto-update" && matches!(v, OptionValue::Bool(true))
    ));
}

#[test]
fn get_option_reads_published_values() {
    use crate::settings::OptionValue;
    let (engine, _rx) = ScriptEngine::new();
    let mut opts = std::collections::HashMap::new();
    opts.insert("font-size".to_string(), OptionValue::Int(13));
    opts.insert("completion-auto".to_string(), OptionValue::Bool(false));
    opts.insert(
        "cursor-style".to_string(),
        OptionValue::Str("bar".to_string()),
    );
    engine.set_options(opts);

    let v = |src: &str| engine.eval(src).unwrap().value;
    assert_eq!(v(r#"(get-option "font-size")"#).as_deref(), Some("13"));
    assert_eq!(
        v(r#"(get-option "completion-auto")"#).as_deref(),
        Some("#f")
    );
    assert_eq!(
        v(r#"(get-option "cursor-style")"#).as_deref(),
        Some("\"bar\"")
    );
    // An unset option reads as #f.
    assert_eq!(v(r#"(get-option "nope")"#).as_deref(), Some("#f"));
}

#[test]
fn get_option_strips_trailing_line_breaks() {
    use crate::settings::OptionValue;
    let (engine, _rx) = ScriptEngine::new();
    let mut opts = std::collections::HashMap::new();
    opts.insert(
        "plugin-zone-id".to_string(),
        OptionValue::Str("abc123\n".to_string()),
    );
    opts.insert(
        "plugin-crlf".to_string(),
        OptionValue::Str("xyz789\r\n\n".to_string()),
    );
    opts.insert(
        "plugin-unicode-sep".to_string(),
        OptionValue::Str("val\u{2028}\u{2029}".to_string()),
    );
    opts.insert(
        "plugin-with-space".to_string(),
        OptionValue::Str(" keep space \n".to_string()),
    );
    engine.set_options(opts);

    let v = |src: &str| engine.eval(src).unwrap().value;
    assert_eq!(
        v(r#"(get-option "plugin-zone-id")"#).as_deref(),
        Some("\"abc123\"")
    );
    assert_eq!(
        v(r#"(get-option "plugin-crlf")"#).as_deref(),
        Some("\"xyz789\"")
    );
    assert_eq!(
        v(r#"(get-option "plugin-unicode-sep")"#).as_deref(),
        Some("\"val\"")
    );
    assert_eq!(
        v(r#"(get-option "plugin-with-space")"#).as_deref(),
        Some("\" keep space \"")
    );
}

#[test]
fn bind_key_accepts_string_and_procedure() {
    let (engine, _rx) = ScriptEngine::new();
    // bind-key lives in the bundled core.scm — load the standard library.
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).unwrap();
    }

    // A string command behaves exactly like define-key.
    let r = engine
        .eval(r#"(bind-key "fundamental" "ctrl-x g" "magit-status")"#)
        .unwrap();
    assert!(matches!(
        r.commands.as_slice(),
        [EditorCommand::DefineKey(m, c, cmd)]
            if m == "fundamental" && c == "ctrl-x g" && cmd == "magit-status"
    ));

    // The canonical 'name symbol resolves to the same define-key path.
    let r = engine
        .eval(r#"(bind-key "fundamental" "ctrl-x s" 'magit-status)"#)
        .unwrap();
    assert!(matches!(
        r.commands.as_slice(),
        [EditorCommand::DefineKey(m, c, cmd)]
            if m == "fundamental" && c == "ctrl-x s" && cmd == "magit-status"
    ));

    // A procedure is stashed and the chord is bound to a run-thunk stub.
    engine
        .eval("(define *fired* #f) (define (mark!) (set! *fired* #t))")
        .unwrap();
    let r = engine
        .eval(r#"(bind-key "fundamental" "ctrl-x h" mark!)"#)
        .unwrap();
    let stub = match r.commands.as_slice() {
        [EditorCommand::DefineKey(_, _, cmd)] => cmd.clone(),
        other => panic!("expected one DefineKey, got {other:?}"),
    };
    assert!(stub.starts_with("run-thunk \"thunk-"), "stub was {stub:?}");

    // Firing the stub (as key dispatch does) runs the procedure.
    engine.eval(&format!("({stub})")).unwrap();
    assert_eq!(engine.eval("*fired*").unwrap().value.as_deref(), Some("#t"));
}

/// `position->byte` maps an LSP (line, UTF-16 column) position to a byte
/// offset, clamping a past-the-end column to the line's newline and a
/// past-the-end line to the end of the buffer — multibyte-aware on both
/// axes (UTF-8 bytes vs UTF-16 columns).
#[test]
fn position_to_byte_resolves_lsp_positions() {
    let (engine, _rx) = ScriptEngine::new();
    // "aé\n𐍈x\n" — é: 2 bytes / 1 UTF-16 unit; 𐍈: 4 bytes / 2 UTF-16 units.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("aé\n𐍈x\n"),
        ..Default::default()
    });
    let eval = |src: &str| engine.eval(src).unwrap().value.unwrap();
    assert_eq!(eval("(position->byte 0 0)"), "0");
    assert_eq!(eval("(position->byte 0 1)"), "1");
    assert_eq!(eval("(position->byte 0 2)"), "3"); // é is 2 bytes wide
    assert_eq!(eval("(position->byte 0 99)"), "3"); // clamps at the newline
    assert_eq!(eval("(position->byte 1 0)"), "4");
    assert_eq!(eval("(position->byte 1 2)"), "8"); // 𐍈: 2 UTF-16 units, 4 bytes
    assert_eq!(eval("(position->byte 1 3)"), "9");
    assert_eq!(eval("(position->byte 99 0)"), "10"); // past-the-end line
}

#[test]
fn package_url_and_option_parsing() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();
    // The leaf segment, with any trailing slash and ".git" stripped.
    assert_eq!(
        v(r#"(pkg--name-from-url "https://github.com/u/macros-foo.git")"#),
        "\"macros-foo\""
    );
    assert_eq!(
        v(r#"(pkg--name-from-url "https://github.com/u/macros-foo")"#),
        "\"macros-foo\""
    );
    assert_eq!(
        v(r#"(pkg--name-from-url "https://github.com/u/macros-foo/")"#),
        "\"macros-foo\""
    );
    // Option lookup over the quoted-symbol plist.
    assert_eq!(
        v(r#"(pkg--opt (list 'ref "v1" 'entry "x.scm") 'entry)"#),
        "\"x.scm\""
    );
    // A missing option is #f (test via a branch — bool repr aside).
    assert_eq!(
        v(r#"(if (pkg--opt (list 'ref "v1") 'entry) "y" "n")"#),
        "\"n\""
    );
}

/// End-to-end: clone a local git repo with `pkg--git`, then `pkg--load` its
/// entry — the entry's definitions land in the engine and the package is
/// marked loaded (so `'depends` can see it). Exercises the git shell-out and
/// the error-isolated load path. Skips cleanly if `git` isn't on PATH.
#[test]
fn package_clone_and_load() {
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        return; // no git in this environment
    }
    let root = std::env::temp_dir().join(format!("macros-pkg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("macros-demo.scm"), "(define demo-loaded 42)\n").unwrap();
    // A repo with one commit (so the clone carries the entry file). Pass the
    // identity inline so it works even where git has no global user config.
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&src)
            .output()
            .unwrap()
    };
    git(&["init", "--quiet"]);
    git(&["-c", "user.email=t@t", "-c", "user.name=t", "add", "."]);
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "--quiet",
        "-m",
        "x",
    ]);

    let dest = root.join("packages").join("macros-demo");
    let (engine, _rx) = ScriptEngine::new();
    for s in crate::runtime::startup_scripts() {
        engine.eval(s).unwrap();
    }

    // Clone, then confirm the working tree arrived.
    let clone = format!(
        r#"(pkg--git (list "clone" "--quiet" "{}" "{}") "clone")"#,
        src.display(),
        dest.display()
    );
    engine.eval(&clone).unwrap();
    assert!(
        dest.join("macros-demo.scm").exists(),
        "clone did not produce the entry file"
    );

    // Load the entry; its define becomes a live binding and it's marked loaded.
    let load = format!(
        r#"(pkg--load "macros-demo" "{}" "macros-demo.scm" #f)"#,
        dest.display()
    );
    engine.eval(&load).unwrap();
    assert_eq!(
        engine.eval("demo-loaded").unwrap().value.as_deref(),
        Some("42")
    );
    assert_eq!(
        engine
            .eval(r#"(if (package-loaded? "macros-demo") "y" "n")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"y\"")
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// The `include` helper (over Steel's `load`) evaluates another file in the
/// same engine, so its `define-key` lands as a real command.
#[test]
fn include_loads_relative_file() {
    let dir = std::env::temp_dir().join(format!("macros-include-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("keys.scm"),
        r#"(define-key "fundamental" "ctrl-z" "undo")"#,
    )
    .unwrap();

    let (engine, _rx) = ScriptEngine::new();
    // The same prelude main.rs injects before init.scm.
    engine.eval(&crate::runtime::include_prelude(&dir)).unwrap();
    let result = engine.eval(r#"(include "keys.scm")"#).unwrap();
    assert!(
        matches!(
            result.commands.as_slice(),
            [EditorCommand::DefineKey(mode, chord, cmd)]
                if mode == "fundamental" && chord == "ctrl-z" && cmd == "undo"
        ),
        "include should run keys.scm's define-key, got {:?}",
        result.commands
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `call-process` runs a subprocess on the engine thread and returns stdout.
#[test]
fn call_process_returns_stdout() {
    let (engine, _rx) = ScriptEngine::new();
    // Compare via a Steel-side trim — the printed repr escapes the trailing
    // newline, so assert on content, not the debug display.
    let out = engine
        .eval(r#"(trim-end (call-process "echo" (list "hello" "world")))"#)
        .unwrap();
    assert_eq!(out.value.as_deref(), Some("\"hello world\""));
}

/// `setenv` records into the spawn overlay and `getenv` reads it back — the
/// bridge config uses to extend PATH for subprocess spawns. Children see
/// it; the real process env (unsound to mutate from a thread) does not.
#[test]
fn setenv_then_getenv_roundtrips() {
    let (engine, _rx) = ScriptEngine::new();
    let out = engine
        .eval(r#"(begin (setenv "MACROS_TEST_VAR" "abc/123") (getenv "MACROS_TEST_VAR"))"#)
        .unwrap();
    assert_eq!(out.value.as_deref(), Some("\"abc/123\""));
    assert!(std::env::var("MACROS_TEST_VAR").is_err());
    let out = engine
        .eval(r#"(trim-end (call-process "/bin/sh" (list "-c" "printf %s \"$MACROS_TEST_VAR\"")))"#)
        .unwrap();
    assert_eq!(out.value.as_deref(), Some("\"abc/123\""));
}

/// A lambda where a callback *name* is expected is an error that says how
/// to pass one, instead of being silently dropped (output went nowhere).
#[test]
fn lambda_callbacks_are_rejected_with_a_hint() {
    let (engine, _rx) = ScriptEngine::new();
    let Err(err) = engine.eval(r#"(make-process "true" '() (lambda (s) s) "")"#) else {
        panic!("a lambda callback should be refused");
    };
    assert!(err.contains("callback->name"), "{err}");
    // Names and "no callback" still work.
    assert!(
        engine
            .eval(r#"(make-process "true" '() 'ignore #f)"#)
            .is_ok()
    );
}

/// Negative integers for unsigned parameters are refused instead of
/// wrapping to 2^64 (a line indent of 1.8e19 columns, a timer that never
/// fires) — both for helper-registered commands and direct closures.
#[test]
fn negative_ints_for_unsigned_params_are_errors() {
    let (engine, _rx) = ScriptEngine::new();
    for src in [
        "(set-line-indent 0 -1)",
        "(run-with-timer -1 'f)",
        "(line-indentation -1)",
        "(marker-position -1)",
    ] {
        let Err(err) = engine.eval(src) else {
            panic!("{src} should fail");
        };
        assert!(err.contains("non-negative"), "{src}: {err}");
    }
    // Valid calls still work, and reals accept integers.
    assert!(engine.eval("(set-line-indent 0 2)").is_ok());
    assert!(engine.eval("(split-window-right-ratio 1)").is_ok());
    assert!(engine.eval("(set-line-scale 0 2)").is_ok());
}

/// A dynamic Helm source that errors reports the error instead of showing
/// an empty list with no explanation.
#[test]
fn failing_candidate_source_reports_its_error() {
    use futures::StreamExt;
    let (engine, mut rx) = ScriptEngine::new();
    engine.dispatch_candidates(0, 1, "no-such-source-fn", "x");
    let mut saw_error = false;
    for _ in 0..2 {
        match futures::executor::block_on(rx.next()).unwrap() {
            ScriptOutcome::Commands {
                message: Some(m), ..
            } => {
                saw_error = m.contains("no-such-source-fn");
            }
            ScriptOutcome::Candidates { candidates, .. } => assert!(candidates.is_empty()),
            _ => {}
        }
    }
    assert!(saw_error);
}

/// A blocking call with a deadline interrupts a runaway function instead
/// of hanging (the UI thread waits on these), and the engine stays usable.
#[test]
fn call_action_within_interrupts_a_runaway_loop() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval("(define (spin) (spin)) (define (quick) (message \"hi\"))")
        .unwrap();
    let started = std::time::Instant::now();
    let (_, error) = engine.call_action_within("spin", std::time::Duration::from_millis(200));
    assert!(error.is_some_and(|e| e.contains("timed out")));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    let (commands, error) = engine.call_action_within("quick", std::time::Duration::from_secs(5));
    assert_eq!(error, None);
    assert!(matches!(commands.as_slice(), [EditorCommand::Message(_)]));
}

/// C-g interrupts a runaway async eval (a looping `M-:`), but leaves a job
/// that only just started alone; the engine keeps working afterwards.
#[test]
fn interrupt_running_stops_a_runaway_async_eval() {
    use std::time::{Duration, Instant};
    let (engine, _rx) = ScriptEngine::new();
    engine.eval("(define (spin) (spin))").unwrap();
    engine.dispatch("(spin)", true);
    // Wait until the loop has run past the C-g age floor.
    std::thread::sleep(Duration::from_millis(400));
    assert!(engine.interrupt_running(), "C-g should interrupt the loop");
    let started = Instant::now();
    assert_eq!(
        engine.eval("(+ 1 2)").unwrap().value.as_deref(),
        Some("3"),
        "the engine survives the interrupt"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // Nothing running: C-g has nothing to interrupt.
    assert!(!engine.interrupt_running());
}

/// A blocking call made while an async job is stuck reports the engine busy
/// at once instead of freezing the UI for its whole timeout.
#[test]
fn call_action_within_fails_fast_behind_a_stuck_job() {
    use std::time::{Duration, Instant};
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval("(define (spin) (spin)) (define (quick) (message \"hi\"))")
        .unwrap();
    engine.dispatch("(spin)", true);
    std::thread::sleep(Duration::from_millis(2500));
    let started = Instant::now();
    let (commands, error) = engine.call_action_within("quick", Duration::from_secs(10));
    assert!(commands.is_empty());
    assert!(error.is_some_and(|e| e.contains("busy")));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(engine.interrupt_running());
}

/// `(render-buffer name mode text faces)` enqueues a `RenderBuffer` with the
/// `(line face)` pairs parsed into `line_faces`.
#[test]
fn render_buffer_parses_faces() {
    let (engine, _rx) = ScriptEngine::new();
    let result = engine
        .eval(
            r#"(render-buffer "*magit*" "magit-status" "a\nb"
                   (list (list 0 "magit-section-heading") (list 1 "magit-file")))"#,
        )
        .unwrap();
    match result.commands.as_slice() {
        [
            EditorCommand::RenderBuffer {
                name,
                mode,
                text,
                line_faces,
                quiet: false,
            },
        ] => {
            assert_eq!(name, "*magit*");
            assert_eq!(mode, "magit-status");
            assert_eq!(text, "a\nb");
            assert_eq!(
                line_faces,
                &[
                    (0, "magit-section-heading".to_string()),
                    (1, "magit-file".to_string())
                ]
            );
        }
        other => panic!("expected one RenderBuffer, got {other:?}"),
    }
}

/// Overlay / fold / text-property primitives parse to their commands.
#[test]
fn overlay_primitives_parse() {
    let (engine, _rx) = ScriptEngine::new();
    match engine
        .eval(r#"(overlay-set-face 3 8 "diff-added")"#)
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::OverlayFace { start, end, face }] => {
            assert_eq!((*start, *end, face.as_str()), (3, 8, "diff-added"));
        }
        other => panic!("expected OverlayFace, got {other:?}"),
    }
    // The batch form queues one OverlayFace per (start end face) triple,
    // skipping malformed entries.
    match engine
        .eval(
            r#"(overlay-set-faces (list (list 3 8 "diff-added")
                                        (list "bad")
                                        (list 9 12 "diff-removed")))"#,
        )
        .unwrap()
        .commands
        .as_slice()
    {
        [
            EditorCommand::OverlayFace {
                start: 3,
                end: 8,
                face: f1,
            },
            EditorCommand::OverlayFace {
                start: 9,
                end: 12,
                face: f2,
            },
        ] => {
            assert_eq!((f1.as_str(), f2.as_str()), ("diff-added", "diff-removed"));
        }
        other => panic!("expected two OverlayFace, got {other:?}"),
    }
    assert!(matches!(
        engine.eval("(fold-lines 2 5)").unwrap().commands.as_slice(),
        [EditorCommand::FoldLines {
            start_line: 2,
            end_line: 5
        }]
    ));
    assert!(matches!(
        engine.eval("(unfold-all)").unwrap().commands.as_slice(),
        [EditorCommand::UnfoldAll]
    ));
    assert!(matches!(
        engine
            .eval("(set-fold-marker 3 #t)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::SetFoldMarker {
            line: 3,
            open: true
        }]
    ));
    assert!(matches!(
        engine
            .eval("(clear-fold-markers)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::ClearFoldMarkers]
    ));
    match engine
        .eval(r#"(put-text-property 0 4 "section" "staged")"#)
        .unwrap()
        .commands
        .as_slice()
    {
        [
            EditorCommand::PutTextProperty {
                start,
                end,
                key,
                value,
            },
        ] => {
            assert_eq!(
                (*start, *end, key.as_str(), value.as_str()),
                (0, 4, "section", "staged")
            );
        }
        other => panic!("expected PutTextProperty, got {other:?}"),
    }
}

/// Keymap introspection (help/discoverability) + the M-x execute mechanism.
#[test]
fn keymap_introspection_and_mx() {
    let (engine, _rx) = ScriptEngine::new();
    let v = |q: &str| engine.eval(q).unwrap().value.unwrap();
    // command-list exposes the built-ins.
    assert_eq!(
        v(r#"(if (member "forward-char" (command-list)) "yes" "no")"#),
        "\"yes\""
    );
    // define-key populates the shadow keymap → key-binding reads it back.
    engine
        .eval(r#"(define-key "fundamental" "ctrl-z" "undo")"#)
        .unwrap();
    assert_eq!(v(r#"(key-binding "fundamental" "ctrl-z")"#), "\"undo\"");
    assert_eq!(
        v(r#"(key-binding "fundamental" "ctrl-q")"#),
        "\"\"",
        "unbound = empty"
    );
    // A later definition wins (matches the real keymap).
    engine
        .eval(r#"(define-key "fundamental" "ctrl-z" "redo")"#)
        .unwrap();
    assert_eq!(v(r#"(key-binding "fundamental" "ctrl-z")"#), "\"redo\"");
    // eval-string is what M-x's execute-command runs.
    assert_eq!(v(r#"(eval-string "(+ 1 2)")"#), "3");
}

/// Range-editing + undo-boundary + buffer-local commands parse.
#[test]
fn editing_primitives_parse() {
    let (engine, _rx) = ScriptEngine::new();
    assert!(matches!(
        engine
            .eval("(delete-region 2 5)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::DeleteRegion { start: 2, end: 5 }]
    ));
    assert!(matches!(
        engine
            .eval("(kill-region-between 2 5)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KillRegionBetween { start: 2, end: 5 }]
    ));
    assert!(matches!(
        engine.eval(r#"(replace-region 1 4 "hi")"#).unwrap().commands.as_slice(),
        [EditorCommand::ReplaceRegion { start: 1, end: 4, text }] if text == "hi"
    ));
    assert!(matches!(
        engine.eval(r#"(insert-at 7 "x")"#).unwrap().commands.as_slice(),
        [EditorCommand::InsertAt { pos: 7, text }] if text == "x"
    ));
    assert!(matches!(
        engine.eval("(undo-boundary)").unwrap().commands.as_slice(),
        [EditorCommand::UndoBoundary]
    ));
    assert!(matches!(
        engine.eval(r#"(buffer-local-set "k" "v")"#).unwrap().commands.as_slice(),
        [EditorCommand::BufferLocalSet { key, value }] if key == "k" && value == "v"
    ));
}

/// Regexp primitives (pure string ops).
#[test]
fn regexp_primitives() {
    let (engine, _rx) = ScriptEngine::new();
    let v = |s: &str| engine.eval(s).unwrap().value.unwrap();
    assert_eq!(v(r#"(string-match "b+" "aabbb")"#), "2");
    assert_eq!(v(r#"(string-match "z" "abc")"#), "-1");
    assert_eq!(v(r#"(length (regexp-captures "(a)(b)" "ab"))"#), "3");
    assert_eq!(v(r#"(car (regexp-captures "(a)(b)" "xaby"))"#), "\"ab\"");
    assert_eq!(
        v(r#"(replace-regexp-in-string "a" "X" "banana")"#),
        "\"bXnXnX\""
    );
    // regexp-quote escapes regex metacharacters (".": 1 char → 2).
    assert_eq!(v(r#"(string-length (regexp-quote "a.b"))"#), "4");
}

/// Markers track positions across edits via `adjust_markers`.
#[test]
fn markers_track_edits() {
    let (engine, _rx) = ScriptEngine::new();
    engine.eval("(define m (make-marker 10))").unwrap();
    assert_eq!(
        engine.eval("(marker-position m)").unwrap().value.as_deref(),
        Some("10")
    );
    // Insert 5 bytes at offset 0 → the marker shifts to 15.
    engine.adjust_markers(0, 0, 5);
    assert_eq!(
        engine.eval("(marker-position m)").unwrap().value.as_deref(),
        Some("15")
    );
    // Delete [2, 8) (6 bytes) → marker (15) shifts back by 6 to 9.
    engine.adjust_markers(2, 8, 0);
    assert_eq!(
        engine.eval("(marker-position m)").unwrap().value.as_deref(),
        Some("9")
    );
    // A marker inside a deleted span collapses to the deletion start.
    engine.eval("(define inside (make-marker 5))").unwrap();
    engine.adjust_markers(3, 7, 0);
    assert_eq!(
        engine
            .eval("(marker-position inside)")
            .unwrap()
            .value
            .as_deref(),
        Some("3")
    );
}

/// Minibuffer + process + macro + line-suffix commands parse.
#[test]
fn misc_primitives_parse() {
    let (engine, _rx) = ScriptEngine::new();
    // `completing-read` / `read-string` are now core.scm wrappers (optional
    // initial value) over the Rust `*-impl` primitives.
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    assert!(matches!(
        engine.eval(r#"(completing-read "Pick: " (list "a" "b") "cb")"#).unwrap().commands.as_slice(),
        [EditorCommand::CompletingRead { candidates, callback, .. }]
            if candidates == &["a", "b"] && callback == "cb"
    ));
    assert!(matches!(
        engine.eval(r#"(y-or-n-p "Sure?" "cb")"#).unwrap().commands.as_slice(),
        [EditorCommand::YesOrNo { callback, .. }] if callback == "cb"
    ));
    assert!(matches!(
        engine.eval(r#"(set-line-suffix 3 "// hint" "dim")"#).unwrap().commands.as_slice(),
        [EditorCommand::SetLineSuffix { line: 3, text, face }] if text == "// hint" && face == "dim"
    ));
    // make-process returns an id and enqueues SendProcess/KillProcess by id.
    assert!(matches!(
        engine
            .eval(r"(kill-process 1)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::KillProcess { id: 1 }]
    ));
    assert!(matches!(
        engine
            .eval(r#"(set-process-buffer 1 "*shell*")"#)
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::SetProcessBuffer { id: 1, name }] if name == "*shell*"
    ));
    assert!(matches!(
        engine
            .eval("(start-kbd-macro)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::StartKbdMacro]
    ));
}

/// The Scheme editing lib (edit.scm) loads and its pure helpers work.
#[test]
fn edit_lib_helpers() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .unwrap();
    // uncomment-line strips the first comment prefix.
    assert_eq!(
        engine
            .eval(r#"(uncomment-line ";; hello" ";; ")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"hello\"")
    );
    // Default comment string (no buffer-local set) is "// ".
    assert_eq!(
        engine.eval("(comment-string)").unwrap().value.as_deref(),
        Some("\"// \"")
    );
}

/// M-; (comment-dwim) picks the leader by language (not always "//"),
/// comments at the line's indentation, toggles back, and honors the
/// buffer-local "comment-string" override.
#[test]
fn comment_dwim_uses_language_leader() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .unwrap();
    let set = |lang: &str, text: &str, point: usize| {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point,
            selections: vec![(point, point)],
            language: lang.into(),
            major_mode: lang.into(),
            ..Default::default()
        });
    };
    let replaced = |cmds: &[C]| {
        cmds.iter()
            .find_map(|c| match c {
                C::ReplaceRegion { start, end, text } => Some((*start, *end, text.clone())),
                _ => None,
            })
            .expect("a ReplaceRegion")
    };
    set("python", "x = 1\n  y = 2\n", 8);
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (6, 13, "  # y = 2".to_string()));
    set("python", "  # y = 2\n", 4);
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (0, 9, "  y = 2".to_string()));
    set("lua", "x = 1", 0);
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (0, 5, "-- x = 1".to_string()));
    // Unknown languages fall back to "// ".
    set("rust", "x", 0);
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (0, 1, "// x".to_string()));
    // A buffer-local leader wins over the language table.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("x"),
        language: "python".into(),
        major_mode: "python".into(),
        locals: vec![("comment-string".into(), "; ".into())],
        ..Default::default()
    });
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (0, 1, "; x".to_string()));
    // Major-mode names ending in "-mode" resolve even when buffer-language is empty.
    for (mode, expected) in [
        ("steel-mode", "\";; \""),
        ("macros-steel-mode", "\";; \""),
        ("python-mode", "\"# \""),
        ("sql-mode", "\"-- \""),
        ("org-mode", "\"# \""),
        ("markdown-mode", "\"<!-- \""),
    ] {
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str("x"),
            language: String::new(),
            major_mode: mode.into(),
            ..Default::default()
        });
        assert_eq!(
            engine.eval("(comment-string)").unwrap().value.as_deref(),
            Some(expected),
            "comment-string for major-mode {mode}"
        );
    }
}

#[test]
fn string_width_align_text_and_read_only_editing_guards() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/expand-region.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/help.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing-extras.scm"))
        .unwrap();

    // string-width counts wide emoji/CJK as 2 columns, ASCII as 1.
    assert_eq!(
        engine
            .eval(r#"(string-width "🚀")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        engine
            .eval(r#"(string-width "中文")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("4")
    );
    // align-text uses display width so wide chars line up visually.
    assert_eq!(
        engine
            .eval(r#"(align-text "🚀 = 1\nabcd = 2" "=")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"🚀   = 1\\nabcd = 2\"")
    );

    // Editing commands refuse read-only buffers without echoing false success.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("b\na\nb\n"),
        read_only: true,
        region: Some((0, 6)),
        ..Default::default()
    });
    assert_eq!(
        engine.eval("(buffer-read-only?)").unwrap().value.as_deref(),
        Some("#t")
    );
    for expr in [
        "(sort-lines)",
        "(delete-duplicate-lines)",
        r#"(flush-lines-finish "a")"#,
        r#"(align-regexp-finish "=")"#,
        "(upcase-region)",
    ] {
        let cmds = engine.eval(expr).unwrap().commands;
        assert!(
            !cmds.iter().any(|c| matches!(c, C::ReplaceRegion { .. })),
            "{expr} must not queue ReplaceRegion on a read-only buffer: {cmds:?}"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, C::Message(m) if m == "Buffer is read-only")),
            "{expr} should echo 'Buffer is read-only': {cmds:?}"
        );
    }
}

/// M-; (comment-dwim) comments/uncomments every line in an active region and
/// deactivates the mark, including regions ending at a trailing newline (C-x h).
#[test]
fn comment_dwim_operates_on_active_region() {
    use EditorCommand as C;
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .unwrap();
    engine
        .eval(include_str!("../../../scheme/editing.scm"))
        .unwrap();
    let replaced = |cmds: &[C]| {
        cmds.iter()
            .find_map(|c| match c {
                C::ReplaceRegion { start, end, text } => Some((*start, *end, text.clone())),
                _ => None,
            })
            .expect("a ReplaceRegion")
    };

    // Active multi-line region spanning two Rust lines with trailing newline.
    let text = "fn a() {}\nfn b() {}\n";
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(text),
        point: text.len(),
        region: Some((0, text.len())),
        selections: vec![(0, text.len())],
        language: "rust".into(),
        major_mode: "rust".into(),
        ..Default::default()
    });
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(
        replaced(&c),
        (0, text.len() - 1, "// fn a() {}\n// fn b() {}".to_string())
    );
    assert!(
        c.iter().any(|cmd| matches!(cmd, C::DeactivateMark)),
        "expected DeactivateMark, got {c:?}"
    );

    // Calling comment-dwim again on the commented region uncomments all lines.
    let commented = "// fn a() {}\n// fn b() {}\n";
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str(commented),
        point: commented.len(),
        region: Some((0, commented.len())),
        selections: vec![(0, commented.len())],
        language: "rust".into(),
        major_mode: "rust".into(),
        ..Default::default()
    });
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(
        replaced(&c),
        (0, commented.len() - 1, "fn a() {}\nfn b() {}".to_string())
    );
    assert!(c.iter().any(|cmd| matches!(cmd, C::DeactivateMark)));

    // An empty active region falls back to commenting the current line.
    engine.set_snapshot(EditorSnapshot {
        text: Rope::from_str("fn a() {}\nfn b() {}\n"),
        point: 2,
        region: Some((2, 2)),
        selections: vec![(2, 2)],
        language: "rust".into(),
        major_mode: "rust".into(),
        ..Default::default()
    });
    let c = engine.eval("(comment-dwim)").unwrap().commands;
    assert_eq!(replaced(&c), (0, 9, "// fn a() {}".to_string()));
}

/// Async primitives parse to their commands.
#[test]
fn async_primitives_parse() {
    let (engine, _rx) = ScriptEngine::new();
    match engine
        .eval(r#"(make-process "grep" (list "-rn" "x" ".") "on-line" "on-done")"#)
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::MakeProcess(p)] => {
            assert_eq!(p.program, "grep");
            assert_eq!(p.args, ["-rn", "x", "."]);
            assert_eq!(p.on_output, "on-line");
            assert_eq!(p.on_exit.as_deref(), Some("on-done"));
            assert!(p.env.0.is_empty(), "no extent open → no env");
        }
        other => panic!("expected MakeProcess, got {other:?}"),
    }
    // Empty on-exit string means "no exit callback".
    match engine
        .eval(r#"(make-process "ls" (list) "on-line" "")"#)
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::MakeProcess(p)] => assert!(p.on_exit.is_none()),
        other => panic!("expected MakeProcess, got {other:?}"),
    }
    assert!(matches!(
        engine.eval(r#"(run-with-timer 500 "tick")"#).unwrap().commands.as_slice(),
        [EditorCommand::RunWithTimer { ms: 500, callback }] if callback == "tick"
    ));
    // make-http-stream pairs its flat key/value header list and keeps body +
    // callbacks intact.
    match engine
        .eval(
            r#"(make-http-stream "https://api.anthropic.com/v1/messages"
                  (list "x-api-key" "sk-test" "anthropic-version" "2023-06-01")
                  "{\"stream\":true}" "on-line" "on-done")"#,
        )
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::HttpStream(args)] => {
            let HttpStreamArgs {
                url,
                headers,
                body,
                on_line,
                on_done,
                ..
            } = args.as_ref();
            assert_eq!(url, "https://api.anthropic.com/v1/messages");
            assert_eq!(
                headers.as_slice(),
                [
                    ("x-api-key".to_string(), "sk-test".to_string()),
                    ("anthropic-version".to_string(), "2023-06-01".to_string()),
                ]
            );
            assert_eq!(body, r#"{"stream":true}"#);
            assert_eq!(on_line, "on-line");
            assert_eq!(on_done, "on-done");
        }
        other => panic!("expected HttpStream, got {other:?}"),
    }
    assert!(matches!(
        engine
            .eval(r"(http-stream-cancel 7)")
            .unwrap()
            .commands
            .as_slice(),
        [EditorCommand::HttpStreamCancel { id: 7 }]
    ));
}

/// `(make-terminal name program args directory)` enqueues a `MakeTerminal`
/// with the requested launch directory and returns a fresh id.
#[test]
fn make_terminal_parses() {
    let (engine, _rx) = ScriptEngine::new();
    match engine
        .eval(r#"(make-terminal "*terminal*" "/bin/fish" (list "-l") "/w/proj")"#)
        .unwrap()
        .commands
        .as_slice()
    {
        [EditorCommand::MakeTerminal(t)] => {
            assert_eq!(t.name, "*terminal*");
            assert_eq!(t.program, "/bin/fish");
            assert_eq!(t.args, ["-l"]);
            assert_eq!(t.directory, "/w/proj");
            assert!(t.id > 0);
        }
        other => panic!("expected MakeTerminal, got {other:?}"),
    }
}

/// `(transient title rows)` enqueues a `Transient` with parsed rows.
#[test]
fn transient_parses_rows() {
    let (engine, _rx) = ScriptEngine::new();
    let result = engine
        .eval(r#"(transient "Commit" (list (list "c" "Commit" "magit-do-commit")))"#)
        .unwrap();
    match result.commands.as_slice() {
        // Flat form → a single untitled column.
        [EditorCommand::Transient { title, columns, .. }] => {
            assert_eq!(title, "Commit");
            assert_eq!(columns.len(), 1);
            assert_eq!(columns[0].title, None);
            let rows = &columns[0].rows;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].key, "c");
            assert_eq!(rows[0].command, "magit-do-commit");
        }
        other => panic!("expected one Transient, got {other:?}"),
    }
}

#[test]
fn transient_parses_columns() {
    let (engine, _rx) = ScriptEngine::new();
    // Grouped form → titled columns.
    let result = engine
        .eval(
            r#"(transient "Menu"
                 (list (list "Edit" (list "c" "Commit" "do-c") (list "a" "Amend" "do-a"))
                       (list "Sync" (list "p" "Push" "do-p"))))"#,
        )
        .unwrap();
    match result.commands.as_slice() {
        [EditorCommand::Transient { columns, .. }] => {
            assert_eq!(columns.len(), 2);
            assert_eq!(columns[0].title.as_deref(), Some("Edit"));
            assert_eq!(columns[0].rows.len(), 2);
            assert_eq!(columns[1].title.as_deref(), Some("Sync"));
            assert_eq!(columns[1].rows[0].key, "p");
        }
        other => panic!("expected one Transient, got {other:?}"),
    }
}

/// The Scheme libs load (no git runs at load — only defines), and the pure
/// helpers magit relies on (named-let lookup, porcelain parsing, transient
/// arg toggles) behave.
#[test]
fn lsp_config_wrapper_registers_languages_and_formatters() {
    let (engine, _rx) = ScriptEngine::new();
    engine
        .eval(include_str!("../../../scheme/core.scm"))
        .expect("core.scm");
    engine
        .eval(include_str!("../../../scheme/lsp.scm"))
        .expect("lsp.scm");

    // plist + extension helpers.
    assert_eq!(
        engine
            .eval("(lsp--plist-get (list 'a 1 'b 2) 'b)")
            .unwrap()
            .value
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        engine
            .eval(r#"(lsp--file-ext "src/main.rs")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"rs\"")
    );
    assert_eq!(
        engine
            .eval(r#"(lsp--file-ext "Makefile")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"\"")
    );

    // A shell formatter registers against every extension of the language.
    engine
        .eval(r#"(lsp-language "rust" 'extensions (list "rs") 'format-on-save (list "rustfmt"))"#)
        .expect("lsp-language");
    assert_eq!(
        engine
            .eval(r#"(car (alist-ref *lsp-formatters* "rs"))"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"rustfmt\"")
    );

    // 'lsp format-on-save enqueues the Rust toggle command, not a shell spec.
    let cmds = engine
        .eval(r#"(lsp-language "go" 'extensions (list "go") 'format-on-save 'lsp)"#)
        .unwrap()
        .commands;
    assert!(
        cmds.iter().any(
            |c| matches!(c, EditorCommand::Lsp(LspCmd::SetFormatOnSave(l, true)) if l == "go")
        ),
        "'lsp format-on-save should enable the Rust path: {cmds:?}"
    );
    // …and registers no shell formatter for .go.
    assert_eq!(
        engine
            .eval(r#"(alist-ref *lsp-formatters* "go")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("#f")
    );
}

#[test]
fn scheme_libs_load_and_helpers_work() {
    let (engine, _rx) = ScriptEngine::new();
    // Load the full bundled library set in real startup order (sorted by
    // name), exactly as production does. Cherry-picking individual files is
    // brittle: e.g. projectile.scm references persistence-dir (defined in
    // persistence.scm), which in turn pulls in helm.scm — and Steel resolves
    // such free identifiers at load time. Loading everything mirrors startup
    // and keeps this test stable as libs gain cross-dependencies.
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script");
    }

    // core.scm helpers.
    assert_eq!(
        engine
            .eval(r#"(basename "/home/me/proj/")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"proj\"")
    );
    assert_eq!(
        engine
            .eval(r#"(path-join "/a/b" "c.rs")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"/a/b/c.rs\"")
    );
    assert_eq!(
        engine
            .eval(r#"(alist-ref (list (cons "k" "v")) "k")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"v\"")
    );

    // steel-mode.scm registers an interactive `steel-mode` command so a
    // buffer can be switched into the Steel keymap by hand (M-x steel-mode),
    // mirroring the editor-aware `macros-steel-mode` builtin.
    assert_eq!(
        engine
            .eval(r#"(if (member "steel-mode" *interactive-commands*) "y" "n")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"y\"")
    );

    // save-excursion macro expands and evaluates (point/goto-char are stubbed
    // by the default snapshot here, but the form must compile and run).
    engine
        .eval(r"(save-excursion (+ 1 2))")
        .expect("save-excursion");

    // The `fuzzy-match` primitive ranks/filters from Scheme (the building
    // block for a Scheme-driven Helm): the non-match drops, tighter first.
    assert_eq!(
        engine
            .eval(r#"(car (fuzzy-match "fbr" (list "unrelated.txt" "foo/bar.rs")))"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"foo/bar.rs\"")
    );

    // projectile root resolution walks up to a marker on the real FS. This
    // crate's dir contains Cargo.toml, so it resolves to the manifest dir.
    let dir = env!("CARGO_MANIFEST_DIR");
    let root = engine
        .eval(&format!("(project-root \"{dir}/src\")"))
        .unwrap()
        .value
        .unwrap();
    assert_eq!(root, format!("\"{dir}\""));

    // A nested git worktree/submodule (`.git` FILE) is its own project even
    // inside another repo (`.git` DIRECTORY): the inner checkout wins.
    let base = std::env::temp_dir().join(format!("macros-wt-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let inner = base.join("wt").join("inner");
    std::fs::create_dir_all(base.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join("src")).unwrap();
    std::fs::write(inner.join(".git"), "gitdir: ../../.git/worktrees/inner\n").unwrap();
    let (base_s, inner_s) = (base.display(), inner.display());
    let root = engine
        .eval(&format!("(project-root \"{inner_s}/src\")"))
        .unwrap()
        .value
        .unwrap();
    assert_eq!(root, format!("\"{inner_s}\""));
    // A plain sub-dir of the outer repo still resolves to the outer root.
    std::fs::create_dir_all(base.join("other")).unwrap();
    let root = engine
        .eval(&format!("(project-root \"{base_s}/other\")"))
        .unwrap()
        .value
        .unwrap();
    assert_eq!(root, format!("\"{base_s}\""));
    let _ = std::fs::remove_dir_all(&base);

    // Porcelain entry parsing.
    assert_eq!(
        engine
            .eval(r#"(entry-path " M src/foo.rs")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"src/foo.rs\"")
    );
    assert_eq!(
        engine
            .eval(r#"(entry-status "?? new.txt")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("\"??\"")
    );

    // Section-at-point lookup against fixed *magit-sections*
    // (heading path type body-start body-end). Line 4 is inside b.rs's body.
    engine
        .eval(
            r#"(set! *magit-sections*
                 (list (list 0 "a.rs" "staged" 1 1)
                       (list 3 "b.rs" "unstaged" 4 7)))"#,
        )
        .unwrap();
    assert_eq!(
        engine
            .eval("(sec-path (magit-section-at-line 5))")
            .unwrap()
            .value
            .as_deref(),
        Some("\"b.rs\"")
    );
    // The heading line itself also resolves to its section.
    assert_eq!(
        engine
            .eval("(sec-path (magit-section-at-line 0))")
            .unwrap()
            .value
            .as_deref(),
        Some("\"a.rs\"")
    );

    // Transient argument toggles.
    engine
        .eval(r#"(transient-toggle-arg "--force" (lambda () #f))"#)
        .unwrap();
    assert_eq!(
        engine
            .eval(r#"(transient-arg-active? "--force")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("#t")
    );
    engine
        .eval(r#"(transient-toggle-arg "--force" (lambda () #f))"#)
        .unwrap();
    assert_eq!(
        engine
            .eval(r#"(transient-arg-active? "--force")"#)
            .unwrap()
            .value
            .as_deref(),
        Some("#f")
    );
}

/// Structural diff view: funcname-context extraction and hunk grouping are
/// pure reshapings of the line hunks (no git, no AST), the grouped emitter
/// lays out sub-headings + foldable spans, and group lookup over
/// *magit-groups* distinguishes a heading (whole-fn staging) from a body
/// line (fold). The view itself is a live global, line view by default.
#[test]
fn structural_diff_grouping() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // Context = text after the second "@@" on the header, trimmed; the rest
    // of the hunk body is ignored (only the first line is read).
    assert_eq!(
        v(r#"(magit-hunk-context "@@ -10,7 +10,8 @@ fn parse_expr(&mut self) {\n+  x")"#),
        "\"fn parse_expr(&mut self) {\""
    );
    // No funcname (top-of-file change, or a language with no pattern) → ""
    // → displayed as "(top level)".
    assert_eq!(v(r#"(magit-hunk-context "@@ -1,3 +1,4 @@\n+x")"#), "\"\"");
    assert_eq!(v(r#"(magit-group-display "")"#), "\"(top level)\"");

    // Consecutive same-context hunks merge; a new context starts a new group.
    engine
        .eval(
            r#"(define gtest
                 (magit-group-hunks
                   (list "@@ -1,2 +1,2 @@ fn a\n x"
                         "@@ -9,2 +9,2 @@ fn a\n y"
                         "@@ -20,2 +20,2 @@ fn b\n z")))"#,
        )
        .unwrap();
    assert_eq!(v("(length gtest)"), "2"); // two groups
    assert_eq!(v("(car (car gtest))"), "\"fn a\""); // first context
    assert_eq!(v("(length (cdr (car gtest)))"), "2"); // fn a holds 2 hunks
    assert_eq!(v("(car (cadr gtest))"), "\"fn b\""); // second context

    // Group lookup over a fixed *magit-groups*
    // (heading body-start body-end type path context).
    engine
        .eval(r#"(set! *magit-groups* (list (list 5 6 9 "unstaged" "a.rs" "fn a")))"#)
        .unwrap();
    // A body line resolves to its group (for TAB fold)…
    assert_eq!(v("(grp-context (magit-group-at-line 6))"), "\"fn a\"");
    // …but only the heading line is a staging target (s/u/k on a whole fn).
    assert_eq!(v("(grp-context (magit-group-on-heading 5))"), "\"fn a\"");
    assert_eq!(v(r#"(if (magit-group-on-heading 6) "y" "n")"#), "\"n\"");

    // End-to-end render path: drive the grouped emitter over a 3-hunk diff
    // (fn a ×2, fn b ×1) on a reset of the render globals, then inspect what
    // it laid down — group count, the fn-a sub-heading text and its foldable
    // body span, and that every hunk is still registered for per-hunk ops.
    engine
        .eval(
            r#"(begin
                 (section-begin)
                 (set! *magit-groups* '()) (set! *magit-hunks* '())
                 (magit-emit-hunks-grouped "hdr"
                   (list "@@ -1,2 +1,2 @@ fn a\n ctx\n+a1"
                         "@@ -9,2 +9,2 @@ fn a\n ctx\n+a2"
                         "@@ -20,2 +20,2 @@ fn b\n ctx\n+b1")
                   "unstaged" "a.rs"))"#,
        )
        .unwrap();
    assert_eq!(v("(length *magit-groups*)"), "2"); // fn a, fn b
    assert_eq!(v("(length *magit-hunks*)"), "3"); // all hunks still per-hunk
    // The fn-a group: heading at line 0, body lines 1..7 (heading + 2×3-line
    // hunks), and the sub-heading text reads "(2 hunks)".
    assert_eq!(v("(grp-context (magit-group-at-line 0))"), "\"fn a\"");
    assert_eq!(v("(grp-body-start (magit-group-at-line 0))"), "1");
    assert_eq!(v("(grp-body-end (magit-group-at-line 0))"), "7");
    assert_eq!(
        v("(list-ref (reverse *section-lines*) 0)"),
        "\"    fn a  (2 hunks)\""
    );
    // fn b starts where fn a's body ends.
    assert_eq!(v("(grp-context (magit-group-at-line 7))"), "\"fn b\"");

    // The view is a live global (so a toggle takes effect on the next
    // render), line view by default.
    assert_eq!(v("(magit-structural?)"), "#f");
    engine
        .eval(r#"(set! *magit-diff-view* "structural")"#)
        .unwrap();
    assert_eq!(v("(magit-structural?)"), "#t");
}

/// Within-line word diff: common prefix/suffix trimming locates the changed
/// middle of a modified line, and the emit path paints exactly that span on
/// the word faces (leaving the rest of the line on the dim body face). The
/// hunk TEXT is never touched — this is overlay-only.
#[test]
fn word_diff_highlights_changed_span() {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).expect("startup script failed to load");
    }
    let v = |e: &str| engine.eval(e).unwrap().value.unwrap_or_default();

    // Prefix/suffix counts (char-indexed).
    assert_eq!(v(r#"(magit-common-prefix "abc" "abx")"#), "2");
    assert_eq!(v(r#"(magit-common-suffix "abc" "xbc" 3)"#), "2");
    // The changed middle of a vs b, as a (start . end) char range. Here only
    // the "-" vs " " at index 8 differs → a one-char span.
    assert_eq!(
        v(r#"(car (magit-change-span "An Emacs-style" "An Emacs style"))"#),
        "8"
    );
    assert_eq!(
        v(r#"(cdr (magit-change-span "An Emacs-style" "An Emacs style"))"#),
        "9"
    );
    // A wholly-shared side (pure insertion on the other) yields an empty span.
    assert_eq!(v(r#"(car (magit-change-span "foo" "foobar"))"#), "3");
    assert_eq!(v(r#"(cdr (magit-change-span "foo" "foobar"))"#), "3");

    // End-to-end: emit a paired -/+ body on a byte-offset reset, then check
    // the accents. Line 0 "-An Emacs-style, x" (18 bytes) sits at byte 0, so
    // line 1 "+An Emacs style, x" starts at byte 19. The changed char is at
    // content index 8 → byte 9 (removed) / byte 28 (added), one byte wide.
    engine
        .eval(
            r#"(begin
                 (section-begin)
                 (magit-emit-hunk-body
                   (list "-An Emacs-style, x" "+An Emacs style, x")))"#,
        )
        .unwrap();
    // The whole modified line sits on the DIM base face (only the change is
    // re-brightened below), so unchanged text recedes.
    assert_eq!(
        v(r#"(if (member (list 0 "magit-removed-dim") *section-faces*) "y" "n")"#),
        "\"y\""
    );
    assert_eq!(
        v(r#"(if (member (list 1 "magit-added-dim") *section-faces*) "y" "n")"#),
        "\"y\""
    );
    // The removed "-" and the added " " are each painted on their word face…
    assert_eq!(
        v(r#"(if (member (list 9 10 "magit-word-removed") *section-accents*) "y" "n")"#),
        "\"y\""
    );
    assert_eq!(
        v(r#"(if (member (list 28 29 "magit-word-added") *section-accents*) "y" "n")"#),
        "\"y\""
    );

    // Unbalanced blocks (2 removed, 1 added) are NOT paired — no word accent.
    engine
        .eval(
            r#"(begin
                 (section-begin)
                 (magit-emit-hunk-body (list "-aaa" "-bbb" "+ccc")))"#,
        )
        .unwrap();
    // "y" = no word-face accent was recorded for the unbalanced block.
    assert_eq!(
        v(
            r#"(if (null? (filter (lambda (a) (or (equal? (nth a 2) "magit-word-removed")
                                                (equal? (nth a 2) "magit-word-added")))
                                *section-accents*)) "y" "n")"#
        ),
        "\"y\""
    );
}

/// Audit fixes in shell/magit/lsp/helm/helix/evil scheme files: shell quoting,
/// `~` expansion, inlay-hint grouping, range merging, screen-line bounds,
/// path-vs-buffer-name lookups.
mod audit_scheme_fix_tests {
    use super::*;

    fn engine_with(text: &str, point: usize, path: &str, visible: (usize, usize)) -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            engine.eval(src).unwrap();
        }
        engine.set_snapshot(EditorSnapshot {
            name: "mod.rs<parser>".into(),
            path: path.into(),
            text: Rope::from_str(text),
            point,
            selections: vec![(point, point)],
            visible_lines: visible,
            ..Default::default()
        });
        engine
    }

    fn value(engine: &ScriptEngine, q: &str) -> String {
        match engine.eval(q) {
            Ok(r) => r.value.unwrap_or_default(),
            Err(e) => panic!("{q}: {e}"),
        }
    }

    #[test]
    fn shell_quote_survives_spaces_and_single_quotes() {
        let e = engine_with("", 0, "", (0, 1));
        assert_eq!(value(&e, r#"(shell-quote "a b")"#), r#""'a b'""#);
        // Round-trip through a real shell.
        let out = value(
            &e,
            r#"(call-process "/bin/sh" (list "-c" (string-append "printf %s " (shell-quote "it's a $x; b"))))"#,
        );
        assert_eq!(out, r#""it's a $x; b""#);
    }

    #[test]
    fn expand_file_name_only_treats_leading_tilde_segment_as_home() {
        let e = engine_with("", 0, "", (0, 1));
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            value(&e, r#"(expand-file-name "/a/b/foo~bar")"#),
            r#""/a/b/foo~bar""#
        );
        assert_eq!(
            value(&e, r#"(expand-file-name "/a/backup.txt~")"#),
            r#""/a/backup.txt~""#
        );
        assert_eq!(
            value(&e, r#"(expand-file-name "/a/b/~/x")"#),
            format!("\"{home}/x\"")
        );
        assert_eq!(
            value(&e, r#"(expand-file-name "~")"#),
            format!("\"{home}/\"")
        );
        assert_eq!(
            value(&e, r#"(expand-file-name "~/")"#),
            format!("\"{home}/\"")
        );
        assert_eq!(value(&e, r#"(expand-file-name "/a/b//etc")"#), r#""/etc""#);
    }

    #[test]
    fn inlay_hints_on_one_line_are_joined_in_character_order() {
        let e = engine_with("", 0, "", (0, 1));
        assert_eq!(
            value(
                &e,
                r#"(lsp--inlay-group (list (list 2 9 ": b") (list 0 1 "x") (list 2 3 ": a")))"#
            ),
            r#"((0 . "  x") (2 . "  : a  : b"))"#
        );
    }

    #[test]
    fn helix_merge_ranges_merges_overlapping_and_touching() {
        let e = engine_with("", 0, "", (0, 1));
        assert_eq!(
            value(
                &e,
                "(helix-merge-ranges (list (cons 0 5) (cons 3 8) (cons 8 9) (cons 12 14)))"
            ),
            "((0 . 9) (12 . 14))"
        );
    }

    #[test]
    fn screen_bottom_excludes_overscan_rows() {
        let text: String = (0..200).map(|i| format!("l{i}\n")).collect();
        // Viewport of ~30.5 rows at the top: Rust reports (0, 32).
        let e = engine_with(&text, 0, "", (0, 32));
        assert_eq!(value(&e, "(evil-visible-bottom (visible-lines))"), "29");
        assert_eq!(value(&e, r#"(evil-screen-line "L" 1)"#), "29");
        assert_eq!(value(&e, r#"(evil-screen-line "H" 1)"#), "0");
        // Clamped at the buffer end: the last real line is the bottom.
        let e = engine_with("a\nb\nc\n", 0, "", (0, 4));
        assert_eq!(value(&e, "(evil-visible-bottom (visible-lines))"), "2");
    }

    #[test]
    fn file_lookups_use_path_not_uniquified_buffer_name() {
        let e = engine_with("", 0, "/src/parser/mod.rs", (0, 1));
        assert_eq!(value(&e, "(lsp--file-ext (lsp--buffer-path))"), r#""rs""#);
        assert_eq!(value(&e, "(magit-blame-file)"), r#""/src/parser/mod.rs""#);
        let e = engine_with("", 0, "/notes/a.md", (0, 1));
        assert_eq!(value(&e, "(rainbow--skip?)"), "#t");
        // Fileless buffers fall back to the name.
        let e = engine_with("", 0, "", (0, 1));
        assert_eq!(value(&e, "(lsp--buffer-path)"), r#""mod.rs<parser>""#);
    }
}

mod audit_fixes {
    use super::*;

    #[test]
    fn directory_of_bare_name_is_current_dir() {
        let (engine, _rx) = ScriptEngine::new();
        let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
        assert_eq!(val(r#"(directory-of "foo.txt")"#), "\"./\"");
        assert_eq!(val(r#"(directory-of "/a/b.txt")"#), "\"/a/\"");
        assert_eq!(val(r#"(directory-of "/a/")"#), "\"/a/\"");
    }

    /// Large stdin + large stdout must not deadlock (stdin is written on its
    /// own thread while output is drained).
    #[cfg(unix)]
    #[test]
    fn call_process_full_streams_large_input_and_output() {
        let (engine, _rx) = ScriptEngine::new();
        let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
        engine
            .eval(r#"(define r (call-process-full "cat" '() (make-string 300000 #\a)))"#)
            .unwrap();
        assert_eq!(val("(car r)"), "\"0\"");
        assert_eq!(val("(string-length (cadr r))"), "300000");
    }

    #[test]
    fn re_search_forward_keeps_context_before_point() {
        let text = "foo bar\nbaz";
        // `^` at point (mid-line) must not match: the line starts earlier.
        assert_eq!(re_search_forward_in(text, 4, "^b"), Some((8, 9)));
        // `\b` sees the character before point.
        assert_eq!(re_search_forward_in(text, 5, r"\bar"), None);
        assert_eq!(re_search_forward_in(text, 0, r"ba."), Some((4, 7)));
        assert_eq!(re_search_forward_in(text, 0, "("), None);
        assert_eq!(re_search_forward_in(text, 99, "a"), None);
    }

    #[test]
    fn resolv_conf_lists_every_parseable_nameserver() {
        let conf = "# c\nnameserver 2001:4860:4860::8888\nnameserver fe80::1%en0\n\
                    nameserver 1.1.1.1 # trailing\nsearch lan\n";
        let ns = net::parse_resolv_conf_nameservers(conf);
        assert_eq!(
            ns,
            vec![
                "2001:4860:4860::8888".parse::<std::net::IpAddr>().unwrap(),
                "1.1.1.1".parse().unwrap(),
            ]
        );
    }

    /// A read timeout mid-line/mid-length keeps the bytes already received;
    /// the next receive returns them with the rest.
    #[test]
    fn socket_recv_timeout_keeps_partial_data() {
        let (engine, _rx) = ScriptEngine::new();
        let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
        engine
            .eval(r#"(define srv (tcp-listen "127.0.0.1" 0))"#)
            .unwrap();
        let port: u16 = val("(tcp-listener-port srv)").parse().unwrap();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let client = std::thread::spawn(move || {
            use std::io::Write;
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.write_all(b"hel").unwrap();
            go_rx.recv().unwrap();
            c.write_all(b"lo\nAB").unwrap();
            go_rx.recv().unwrap();
            c.write_all(b"CD").unwrap();
            go_rx.recv().unwrap();
        });
        engine.eval("(define conn (tcp-accept srv))").unwrap();
        assert!(val("(socket-set-timeout conn 200)").contains("#t"));
        assert_eq!(val("(socket-recv-line conn)"), "\"\"");
        go_tx.send(()).unwrap();
        assert_eq!(val("(socket-recv-line conn)"), "\"hello\\n\"");
        // "AB" arrived; asking for 4 times out, then completes with "CD".
        assert_eq!(val("(socket-recv-bytes conn 4)"), "\"\"");
        go_tx.send(()).unwrap();
        assert_eq!(val("(socket-recv-bytes conn 4)"), "\"ABCD\"");
        go_tx.send(()).unwrap();
        client.join().unwrap();
        assert!(val("(socket-close conn)").contains("#t"));
        assert!(val("(tcp-listener-close srv)").contains("#t"));
    }

    #[test]
    fn sqlite_binds_numbers_and_rejects_bad_params() {
        let (engine, _rx) = ScriptEngine::new();
        let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
        engine
            .eval(r#"(define db (sqlite-open ":memory:"))"#)
            .unwrap();
        assert_eq!(
            val(r#"(sqlite-exec db "CREATE TABLE t (n INTEGER, ok INTEGER);" (list))"#),
            "#t"
        );
        // Numbers and booleans bind cleanly instead of being silently dropped into NULL.
        assert_eq!(
            val(r#"(sqlite-exec db "INSERT INTO t VALUES (?, ?)" (list 42 #t))"#),
            "#t"
        );
        assert_eq!(
            val(r#"(sqlite-query db "SELECT n, ok FROM t" (list))"#),
            "(\"42\\u{1f}1\")"
        );
        // An unsupported bind parameter fails cleanly instead of inserting NULL.
        assert_eq!(
            val(r#"(sqlite-exec db "INSERT INTO t VALUES (?, ?)" (list (hash) 1))"#),
            "#f"
        );
        assert!(
            val("(sqlite-last-error)").contains("unsupported SQL bind parameter"),
            "expected sqlite-last-error to report bad param"
        );
        assert_eq!(
            val(r#"(sqlite-query db "SELECT COUNT(*) FROM t" (list))"#),
            "(\"1\")"
        );
        assert_eq!(val("(sqlite-close db)"), "#t");
    }

    #[test]
    fn set_marker_ignores_unallocated_ids_and_adjust_guards_inverted_ranges() {
        let (engine, _rx) = ScriptEngine::new();
        let val = |src: &str| engine.eval(src).unwrap().value.unwrap();
        engine.eval("(set-marker 1 99)").unwrap();
        assert_eq!(val("(marker-position 1)"), "-1");
        let id = val("(make-marker 10)");
        assert_eq!(id, "1");
        assert_eq!(val("(marker-position 1)"), "10");
        engine.eval("(set-marker 1 25)").unwrap();
        assert_eq!(val("(marker-position 1)"), "25");
        // Inverted range must be a safe no-op rather than panic/wrap.
        engine.adjust_markers(20, 10, 5);
        assert_eq!(val("(marker-position 1)"), "25");
    }

    #[test]
    fn non_finite_ratios_are_rejected_and_bools_render_as_excel_text() {
        let (engine, _rx) = ScriptEngine::new();
        let cmds = engine
            .eval("(split-window-right-ratio (/ 0.0 0.0))")
            .unwrap()
            .commands;
        assert!(matches!(
            cmds.as_slice(),
            [EditorCommand::SplitWindowRightRatio(r)] if r.is_finite()
        ));
        let cmds = engine
            .eval(r#"(set-window-layout (list 'split #t (/ 0.0 0.0) (list 'leaf "a" "" 0 #t) (list 'leaf "b" "" 0 #f)))"#)
            .unwrap()
            .commands;
        assert!(cmds.is_empty(), "NaN split ratio must be rejected");
        assert_eq!(
            crate::script::convert::steel_value_text(&macros_scheme::SchemeValue::Bool(true)),
            "TRUE"
        );
        assert_eq!(
            crate::script::convert::steel_value_text(&macros_scheme::SchemeValue::Bool(false)),
            "FALSE"
        );
    }

    #[test]
    fn scheme_correctness_hooks_core_helpers_and_setters() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("hooks") {
            engine.eval(src).unwrap();
        }
        // `add-hook` and `remove-hook` accept symbol hook names.
        let added = engine.eval("(add-hook 'my-test-hook 'my-fn)").unwrap();
        assert!(matches!(
            added.commands.as_slice(),
            [EditorCommand::AddHook(hook, function)]
                if hook == "my-test-hook" && function == "my-fn"
        ));
        let removed = engine.eval("(remove-hook 'my-test-hook 'my-fn)").unwrap();
        assert!(matches!(
            removed.commands.as_slice(),
            [EditorCommand::RemoveHook(hook, function)]
                if hook == "my-test-hook" && function == "my-fn"
        ));
        // `buffer-state-get` preserves stored `#f`.
        let v = engine
            .eval(r#"(let ((st (buffer-state-set '() #f))) (buffer-state-get st #t))"#)
            .unwrap()
            .value
            .unwrap();
        assert_eq!(v, "#f");
        // `html-decode-entities` honors nbsp override for `&nbsp;`.
        let nbsp = engine
            .eval(r#"(html-decode-entities "a&nbsp;b&#160;c" "_")"#)
            .unwrap()
            .value
            .unwrap();
        assert_eq!(nbsp, "\"a_b_c\"");
        // `string-trim` strips CRLF `\r` too.
        let trimmed = engine
            .eval(r#"(string-trim "  \t\r")"#)
            .unwrap()
            .value
            .unwrap();
        assert_eq!(trimmed, "\"\"");
        // `with-process-env` pops its env frame even when thunk raises an error.
        let popped = engine
            .eval(
                r#"(begin
                     (with-handler (lambda (_) #f)
                       (with-process-env (list "TEST_LEAK=secret") (lambda () (error "boom"))))
                     (getenv "TEST_LEAK"))"#,
            )
            .unwrap()
            .value
            .unwrap();
        assert_eq!(popped, "\"\"");
        // `set-fill-column!` mutates `*fill-column*` inside core.scm.
        let fc = engine
            .eval("(begin (set-fill-column! 100) *fill-column*)")
            .unwrap()
            .value
            .unwrap();
        assert_eq!(fc, "100");
    }

    #[test]
    fn hotpath_perf_optimizations_preserve_semantics() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("completion") {
            engine.eval(src).unwrap();
        }
        // `re-search-forward` respects narrow limit and trailing context.
        let text = "alpha beta\ngamma delta\n";
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(text),
            point: 0,
            narrow: Some((0, 10)),
            ..Default::default()
        });
        assert_eq!(
            engine
                .eval(r#"(re-search-forward "beta$")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("(6 10)")
        );
        assert_eq!(
            engine
                .eval(r#"(re-search-forward "gamma")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("()")
        );
        // `dabbrev-capf` uses `buffer-search-all`: finds matching prefix words,
        // skips exact prefix and mid-word suffixes.
        let code = "foo foo-bar baz_foo-qux foo_1 foo-bar";
        engine.set_snapshot(EditorSnapshot {
            text: Rope::from_str(code),
            point: 3,
            ..Default::default()
        });
        assert_eq!(
            engine
                .eval(r#"(dabbrev-capf "foo")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("(\"foo-bar\" \"foo_1\")")
        );
        // `lines-byte-offset` O(i) walk handles multibyte lines.
        assert_eq!(
            engine
                .eval(r#"(lines-byte-offset (list "ab" "é" "cd") 2)"#)
                .unwrap()
                .value
                .as_deref(),
            Some("6")
        );
        // `define-key` / `key-binding` / `keys-with-prefix` map shadow overwrites cleanly.
        engine
            .eval(r#"(begin (define-key "m" "ctrl-x b" 'old) (define-key "m" "ctrl-x b" 'new) (define-key "m" "ctrl-x a" 'first))"#)
            .unwrap();
        assert_eq!(
            engine
                .eval(r#"(key-binding "m" "ctrl-x b")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("\"new\"")
        );
        assert_eq!(
            engine
                .eval(r#"(keys-with-prefix "m" "ctrl-x ")"#)
                .unwrap()
                .value
                .as_deref(),
            Some("(\"ctrl-x a\\tfirst\" \"ctrl-x b\\tnew\")")
        );
    }

    #[test]
    fn ergonomics_callbacks_cycles_and_cross_platform_guards() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("derived-mode") {
            engine.eval(src).unwrap();
        }
        // `grid-read-range` uses `Callback`, rejecting raw lambdas with a hint.
        let Err(err) = engine.eval(r#"(grid-read-range "A1:B2" (lambda (x) x))"#) else {
            panic!("grid-read-range should reject a raw lambda");
        };
        assert!(
            err.contains("callback->name"),
            "expected callback->name hint, got: {err}"
        );
        // `multiplexer-host-kick-client` rejects negative client ids.
        assert!(engine.eval("(multiplexer-host-kick-client -1)").is_err());
        // `derived-mode--run-setup` breaks cycles instead of recursing forever.
        engine
            .eval(
                r#"(begin
                     (derived-mode--register-setup! "cyc-a" "cyc-b" (lambda () #t))
                     (derived-mode--register-setup! "cyc-b" "cyc-a" (lambda () #t))
                     (derived-mode--run-setup "cyc-a"))"#,
            )
            .unwrap();
    }

    #[test]
    fn lsp_language_init_options_settings_and_debounce() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("lsp") {
            engine.eval(src).unwrap();
        }
        let res = engine
            .eval(
                r#"(lsp-language "rust"
                     'extensions '("rs")
                     'command "rust-analyzer"
                     'init-options (hash 'check (hash 'command "clippy"))
                     'settings "{\"rust-analyzer\":{\"cargo\":{\"allFeatures\":true}}}")"#,
            )
            .unwrap();

        let init_json = res.commands.iter().find_map(|c| match c {
            EditorCommand::Lsp(LspCmd::SetInitOptions(lang, json)) if lang == "rust" => {
                Some(json.as_str())
            }
            _ => None,
        });
        let init_val: serde_json::Value =
            serde_json::from_str(init_json.expect("SetLspInitOptions queued")).unwrap();
        assert_eq!(init_val["check"]["command"], "clippy");

        let settings_json = res.commands.iter().find_map(|c| match c {
            EditorCommand::Lsp(LspCmd::SetSettings(lang, json)) if lang == "rust" => {
                Some(json.as_str())
            }
            _ => None,
        });
        let settings_val: serde_json::Value =
            serde_json::from_str(settings_json.expect("SetLspSettings queued")).unwrap();
        assert_eq!(settings_val["rust-analyzer"]["cargo"]["allFeatures"], true);

        // Passing #f clears init-options and settings with empty strings.
        let cleared = engine
            .eval(r#"(lsp-language "rust" 'init-options #f 'settings #f)"#)
            .unwrap();
        assert!(cleared.commands.iter().any(|c| matches!(
            c,
            EditorCommand::Lsp(LspCmd::SetInitOptions(lang, s)) if lang == "rust" && s.is_empty()
        )));
        assert!(cleared.commands.iter().any(|c| matches!(
            c,
            EditorCommand::Lsp(LspCmd::SetSettings(lang, s)) if lang == "rust" && s.is_empty()
        )));

        // `lsp--live-debounce-ms` defaults to 300 and respects `lsp-live-debounce-ms`.
        assert_eq!(
            engine
                .eval("(lsp--live-debounce-ms)")
                .unwrap()
                .value
                .as_deref(),
            Some("300")
        );
        let mut opts = std::collections::HashMap::new();
        opts.insert(
            "lsp-live-debounce-ms".to_string(),
            crate::settings::OptionValue::Int(125),
        );
        engine.set_options(opts);
        assert_eq!(
            engine
                .eval("(lsp--live-debounce-ms)")
                .unwrap()
                .value
                .as_deref(),
            Some("125")
        );
    }

    #[test]
    fn fill_column_option_and_themes_directory_primitive() {
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps("core") {
            engine.eval(src).unwrap();
        }
        // `set-fill-column!` updates `*fill-column*` and emits `set-option "fill-column"`.
        let res = engine.eval("(set-fill-column! 100)").unwrap();
        assert!(res.commands.iter().any(|c| matches!(
            c,
            EditorCommand::SetOption(k, crate::settings::OptionValue::Int(100)) if k == "fill-column"
        )));
        // `effective-fill-column` falls back to `*fill-column*` when unset, and honors `fill-column` option.
        assert_eq!(
            engine
                .eval("(effective-fill-column)")
                .unwrap()
                .value
                .as_deref(),
            Some("100")
        );
        let mut opts = std::collections::HashMap::new();
        opts.insert(
            "fill-column".to_string(),
            crate::settings::OptionValue::Int(120),
        );
        engine.set_options(opts);
        assert_eq!(
            engine
                .eval("(effective-fill-column)")
                .unwrap()
                .value
                .as_deref(),
            Some("120")
        );
        // `(themes-directory)` returns `<config-dir>/themes`.
        let dir = engine.eval("(themes-directory)").unwrap().value.unwrap();
        assert!(dir.ends_with("themes\""), "expected themes dir, got {dir}");
    }
}
