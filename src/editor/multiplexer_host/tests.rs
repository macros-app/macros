use std::net::{IpAddr, Ipv4Addr, TcpStream};

use gpui::TestAppContext;
use rustls::StreamOwned;
use rustls::pki_types::ServerName;

use super::*;
use crate::multiplexer::protocol::{WireTermDelta, WireTermRow};
use crate::multiplexer::transport::local_https::{LocalHttpsTransport, client_tls_config};

fn connect_ws(
    addr: std::net::SocketAddr,
    fp: &str,
    token: &str,
) -> ::net::ws::WebSocket<StreamOwned<rustls::ClientConnection, TcpStream>> {
    let cfg = client_tls_config(Some(fp)).unwrap();
    let sock = TcpStream::connect(addr).unwrap();
    let conn =
        rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
    let tls = StreamOwned::new(conn, sock);
    let auth = format!("Bearer {token}");
    let mut ws = ::net::ws::client_with_config(
        &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
        &[("Authorization", auth.as_str())],
        tls,
        None,
    )
    .unwrap();
    ws.send(::net::ws::Message::Text(
        serde_json::to_string(&ClientMsg::Hello {
            protocol_min: 1,
            protocol_max: 1,
            client_name: "test-client".into(),
            capabilities: vec![],
        })
        .unwrap(),
    ))
    .unwrap();
    let _ = ws.read().unwrap(); // Welcome
    ws
}

#[gpui::test]
fn host_multiplexes_inactive_text_grid_hex_and_excludes_secrets(cx: &mut TestAppContext) {
    test_context(cx);
    let editor = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();

    let (text_id, grid_id, hex_id) = editor.update(cx, |e, cx| {
        // Open a secret buffer that MUST be excluded from multiplexer.
        e.switch_to_doc(make_document("*authinfo*".into(), None, "secret-pass"));
        // Open a text buffer, a grid buffer, a hex buffer, and finally focus another buffer.
        let text_doc = make_document("notes.txt".into(), None, "hello world");
        let text_id = text_doc.id;
        e.switch_to_doc(text_doc);

        let wb = sheets::grid::model::Workbook::from_cells(
            "Sheet1",
            vec![
                (0, 0, "10".into()),
                (1, 0, "20".into()),
                (2, 0, sheets::formula::engine::store_formula("=SUM(A1:A2)")),
            ],
        );
        let mut gdoc = make_document("sheet.csv".into(), None, "");
        let mut gd = grid::GridDoc::new(wb, Some("csv".into()), 0, &e.grid_ui.opts);
        gd.had_formulas = true;
        let src = sheets::WorkbookSource::with_other_sheets(&gd.wb, 0, &gd.xlsx.other_sheets);
        gd.formulas.rebuild(&src);
        gd.formulas.recalc(&src, None);
        gdoc.grid = Some(Box::new(gd));
        let grid_id = gdoc.id;
        e.switch_to_doc(gdoc);

        let mut hdoc = make_document("bin.dat".into(), None, "");
        hdoc.hex = Some(Box::new(hexbuf::HexDoc::new(vec![0xDE, 0xAD, 0xBE, 0xEF])));
        let hex_id = hdoc.id;
        e.switch_to_doc(hdoc);

        // Host focuses a completely different active buffer (`host.rs`) so
        // notes.txt, sheet.csv, and bin.dat are ALL inactive!
        e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t1".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        (text_id, grid_id, hex_id)
    });

    // Drive client operations on a background thread while pumping GPUI's foreground executor!
    let fp_c = fp.clone();
    let client_thread = std::thread::spawn(move || {
        let mut ws = connect_ws(addr, &fp_c, "t1");

        // 1. ListBuffers must omit *authinfo* and include notes.txt, sheet.csv, bin.dat, host.rs.
        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::ListBuffers).unwrap(),
        ))
        .unwrap();
        let bl: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        let ServerMsg::BufferList { buffers, .. } = bl else {
            panic!("expected BufferList, got {bl:?}");
        };
        assert!(
            !buffers.iter().any(|b| b.name == "*authinfo*"),
            "*authinfo* must be excluded by default"
        );
        assert!(
            buffers
                .iter()
                .any(|b| b.buf_id == text_id && b.kind == BufferKind::Text)
        );
        assert!(
            buffers
                .iter()
                .any(|b| b.buf_id == grid_id && b.kind == BufferKind::Grid)
        );
        assert!(
            buffers
                .iter()
                .any(|b| b.buf_id == hex_id && b.kind == BufferKind::Hex)
        );

        // 2. Subscribe & edit inactive text buffer `notes.txt`.
        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::Subscribe {
                buf_id: text_id,
                last_seen_rev: None,
                viewport: None,
            })
            .unwrap(),
        ))
        .unwrap();
        let snap: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            snap,
            ServerMsg::TextSnapshot { ref text, .. } if text == "hello world"
        ));

        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::TextEdit {
                buf_id: text_id,
                base_rev: 0,
                client_op_id: 1,
                edits: vec![ByteEdit::new(11, 11, "!")],
            })
            .unwrap(),
        ))
        .unwrap();
        let delta: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            delta,
            ServerMsg::TextDelta {
                rev: 1,
                ack_client_op: Some(1),
                ..
            }
        ));

        // 3. Subscribe & edit inactive Grid buffer (`A1` = 100 -> `=SUM(A1:A2)` becomes 120!).
        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::Subscribe {
                buf_id: grid_id,
                last_seen_rev: None,
                viewport: None,
            })
            .unwrap(),
        ))
        .unwrap();
        let gsnap: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(gsnap, ServerMsg::GridSnapshot { .. }));

        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::GridOp {
                buf_id: grid_id,
                base_rev: 0,
                client_op_id: 2,
                op: GridMutation::SetCell {
                    sheet: 0,
                    row: 0,
                    col: 0,
                    input: "100".into(),
                },
            })
            .unwrap(),
        ))
        .unwrap();
        let gdelta: ServerMsg =
            serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        let ServerMsg::GridDelta { delta, .. } = gdelta else {
            panic!("expected GridDelta, got {gdelta:?}");
        };
        assert!(
            delta
                .cells
                .iter()
                .any(|c| c.row == 2 && c.col == 0 && c.display == "120"),
            "formula cell A3 should recalculate to 120: {delta:?}"
        );

        // 4. Subscribe & overwrite byte 0 of inactive Hex buffer (`0xDE` -> `0xCA`).
        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::Subscribe {
                buf_id: hex_id,
                last_seen_rev: None,
                viewport: None,
            })
            .unwrap(),
        ))
        .unwrap();
        let hsnap: ServerMsg = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(hsnap, ServerMsg::HexSnapshot { byte_len: 4, .. }));

        ws.send(::net::ws::Message::Text(
            serde_json::to_string(&ClientMsg::HexEdit {
                buf_id: hex_id,
                base_rev: 0,
                client_op_id: 3,
                op: HexMutation::Overwrite {
                    offset: 0,
                    bytes_b64: B64.encode([0xCA]),
                },
            })
            .unwrap(),
        ))
        .unwrap();
        let hdelta: ServerMsg =
            serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert!(matches!(
            hdelta,
            ServerMsg::HexDelta {
                new_len: 4,
                ack_client_op: Some(3),
                ..
            }
        ));

        let _ = ws.close();
    });

    // Pump GPUI foreground while client thread runs.
    while !client_thread.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    client_thread.join().unwrap();

    // Verify host state: active buffer is STILL `host.rs` untouched, while
    // all three inactive buffers reflect the remote edits!
    editor.update(cx, |e, cx| {
        assert_eq!(e.active.name, "host.rs");
        assert_eq!(e.active.buffer.full_text(), "fn main() {}");
        assert_eq!(
            e.doc_by_id(text_id).unwrap().buffer.full_text(),
            "hello world!"
        );
        assert_eq!(
            e.doc_by_id(hex_id)
                .unwrap()
                .hex
                .as_ref()
                .unwrap()
                .data
                .bytes(),
            &[0xCA, 0xAD, 0xBE, 0xEF]
        );
        e.stop_multiplexer_host("test done", cx);
    });
}

#[gpui::test]
fn host_intercepts_remote_transient_switches_sticky_and_helm_choice(cx: &mut TestAppContext) {
    test_context(cx);
    let editor = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();

    let special_id = editor.update(cx, |e, cx| {
        // Register a self-contained test special mode synchronously so keymaps
        // and Scheme definitions are installed before the client connects.
        let (setup_cmds, setup_err) = e.script.eval_collecting(
            r#"
            (define *multiplexer-test-amend* #f)
            (define *multiplexer-test-steps* 0)
            (define *multiplexer-test-picked* "")

            (define (multiplexer-test-menu)
              (transient "Test Menu"
                (list
                  (list "Switches"
                        (list "a"
                              (if *multiplexer-test-amend* "[x] Amend" "[ ] Amend")
                              'multiplexer-test-toggle-amend))
                  (list "Actions"
                        (list "shift-p" "Pick" 'multiplexer-test-pick-helm)
                        (list "x" "Run" 'multiplexer-test-run)))))

            (define (multiplexer-test-toggle-amend)
              (set! *multiplexer-test-amend* (not *multiplexer-test-amend*))
              (multiplexer-test-menu))

            (define (multiplexer-test-pick-helm)
              (helm (list (list "Pick target" (list "alpha" "beta") 'multiplexer-test-on-pick))))

            (define (multiplexer-test-on-pick choice)
              (set! *multiplexer-test-picked* choice))

            (define (multiplexer-test-run)
              (set! *multiplexer-test-picked* "ran"))

            (define (multiplexer-test-sticky)
              (transient-sticky "Debug"
                (list
                  (list "n" "Next" 'multiplexer-test-step)
                  (list "q" "Quit" 'multiplexer-test-quit))))

            (define (multiplexer-test-step)
              (set! *multiplexer-test-steps* (+ *multiplexer-test-steps* 1)))

            (define (multiplexer-test-quit)
              (transient-quit))

            (define-key "multiplexer-test-special" "?" 'multiplexer-test-menu)
            (define-key "multiplexer-test-special" "d" 'multiplexer-test-sticky)
            "#,
        );
        assert!(setup_err.is_none(), "setup eval error: {setup_err:?}");
        for cmd in setup_cmds {
            e.apply_command(cmd, cx);
        }

        let mut sdoc = make_document("*test-special*".into(), None, "special content");
        sdoc.special = Some("multiplexer-test-special".into());
        sdoc.read_only = true;
        let special_id = sdoc.id;
        e.switch_to_doc(sdoc);

        // Switch host active buffer elsewhere AND open a host-local transient so we
        // verify remote actions never clobber the host user's open transient UI!
        e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));
        e.open_transient(
            "Host Local".into(),
            vec![crate::script::TransientColumn {
                title: None,
                rows: vec![crate::script::TransientItem {
                    key: "h".into(),
                    label: "Local".into(),
                    command: "noop".into(),
                }],
            }],
            false,
            cx,
        );

        // Use ReadWrite (non-Owner!) permissions to prove normal edit peers can use
        // host-offered transients & Helm choices while forged commands are rejected.
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-rw".into(),
                level: AccessLevel::ReadWrite,
            },
            "workstation".into(),
            cx,
        );
        special_id
    });

    let fp_c = fp.clone();
    let client_thread = std::thread::spawn(move || {
        let cfg = client_tls_config(Some(&fp_c)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        let conn =
            rustls::ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let mut ws = ::net::ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", "Bearer t-rw")],
            tls,
            None,
        )
        .unwrap();
        let send =
            |ws: &mut ::net::ws::WebSocket<StreamOwned<rustls::ClientConnection, TcpStream>>,
             msg: &ClientMsg| {
                ws.send(::net::ws::Message::Text(
                    serde_json::to_string(msg).unwrap(),
                ))
                .unwrap();
            };
        let recv = |ws: &mut ::net::ws::WebSocket<
            StreamOwned<rustls::ClientConnection, TcpStream>,
        >|
         -> ServerMsg {
            serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
        };

        send(
            &mut ws,
            &ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "ios-test".into(),
                capabilities: vec![],
            },
        );
        let ServerMsg::Welcome { capabilities, .. } = recv(&mut ws) else {
            panic!("expected Welcome");
        };
        assert!(
            capabilities.iter().any(|c| c == "transients"),
            "expected 'transients' capability, got {capabilities:?}"
        );

        // 1. Press `?` on inactive special buffer -> TransientOpen with switch + key_display.
        send(
            &mut ws,
            &ClientMsg::SpecialAction {
                buf_id: special_id,
                action: SpecialInput::Key { chord: "?".into() },
                point: 0,
            },
        );
        let ServerMsg::TransientOpen {
            transient_id: tid1,
            buf_id,
            title,
            sticky,
            columns,
        } = recv(&mut ws)
        else {
            panic!("expected TransientOpen");
        };
        assert_eq!(buf_id, special_id);
        assert_eq!(title, "Test Menu");
        assert!(!sticky);
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].rows[0].switch_state, Some(false));
        assert_eq!(columns[1].rows[0].key, "shift-p");
        assert_eq!(columns[1].rows[0].key_display.as_deref(), Some("P"));

        // 2. Forged command NOT in transient allowlist -> ErrorCode::Forbidden!
        send(
            &mut ws,
            &ClientMsg::TransientInvoke {
                transient_id: tid1,
                buf_id: special_id,
                command: "shell-command".into(),
                point: 0,
            },
        );
        assert!(matches!(
            recv(&mut ws),
            ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        ));

        // 3. Toggle switch row -> receives refreshed TransientOpen with switch_state: Some(true).
        send(
            &mut ws,
            &ClientMsg::TransientInvoke {
                transient_id: tid1,
                buf_id: special_id,
                command: "multiplexer-test-toggle-amend".into(),
                point: 0,
            },
        );
        let ServerMsg::TransientOpen {
            transient_id: tid2,
            columns: cols2,
            ..
        } = recv(&mut ws)
        else {
            panic!("expected refreshed TransientOpen");
        };
        assert_ne!(tid2, tid1);
        assert_eq!(cols2[0].rows[0].switch_state, Some(true));
        assert_eq!(cols2[0].rows[0].label, "[x] Amend");

        // 4. Invoke Helm-choice row -> TransientClose + PromptRequest { Choice, candidates }.
        send(
            &mut ws,
            &ClientMsg::TransientInvoke {
                transient_id: tid2,
                buf_id: special_id,
                command: "multiplexer-test-pick-helm".into(),
                point: 0,
            },
        );
        assert_eq!(
            recv(&mut ws),
            ServerMsg::TransientClose { transient_id: tid2 }
        );
        let ServerMsg::PromptRequest {
            prompt_id,
            kind,
            prompt,
            candidates,
            ..
        } = recv(&mut ws)
        else {
            panic!("expected PromptRequest for Helm choice");
        };
        assert_eq!(kind, PromptKind::Choice);
        assert_eq!(prompt, "Pick target: ");
        assert_eq!(candidates, vec!["alpha", "beta"]);

        // 5. Answer Helm choice prompt with "beta".
        send(
            &mut ws,
            &ClientMsg::PromptResponse {
                prompt_id,
                answer: Some("beta".into()),
            },
        );

        // 6. Open sticky transient (`d`), step twice on same transient_id, then quit.
        send(
            &mut ws,
            &ClientMsg::SpecialAction {
                buf_id: special_id,
                action: SpecialInput::Key { chord: "d".into() },
                point: 0,
            },
        );
        let ServerMsg::TransientOpen {
            transient_id: sticky_id,
            title: sticky_title,
            sticky: is_sticky,
            ..
        } = recv(&mut ws)
        else {
            panic!("expected sticky TransientOpen");
        };
        assert_eq!(sticky_title, "Debug");
        assert!(is_sticky);

        for seq in 1..=2 {
            send(
                &mut ws,
                &ClientMsg::TransientInvoke {
                    transient_id: sticky_id,
                    buf_id: special_id,
                    command: "multiplexer-test-step".into(),
                    point: 0,
                },
            );
            // Ping confirms the sticky invoke finished without closing.
            send(&mut ws, &ClientMsg::Ping { seq });
            assert_eq!(recv(&mut ws), ServerMsg::Pong { seq });
        }

        // Quit row calls (transient-quit) -> TransientClose.
        send(
            &mut ws,
            &ClientMsg::TransientInvoke {
                transient_id: sticky_id,
                buf_id: special_id,
                command: "multiplexer-test-quit".into(),
                point: 0,
            },
        );
        assert_eq!(
            recv(&mut ws),
            ServerMsg::TransientClose {
                transient_id: sticky_id
            }
        );

        let _ = ws.close();
    });

    while !client_thread.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    client_thread.join().unwrap();

    editor.update(cx, |e, cx| {
        // Host active buffer AND host-local transient were never disturbed!
        assert_eq!(e.active.name, "host.rs");
        assert_eq!(
            e.transient_view().map(|v| v.title),
            Some("Host Local".to_string())
        );
        // Verify Scheme state mutated by remote Helm choice & sticky steps!
        let picked = e.script.eval("*multiplexer-test-picked*").unwrap().value;
        assert_eq!(picked.as_deref(), Some("\"beta\""));
        let steps = e.script.eval("*multiplexer-test-steps*").unwrap().value;
        assert_eq!(steps.as_deref(), Some("2"));
        e.stop_multiplexer_host("test done", cx);
    });
}

#[gpui::test]
fn client_handles_remote_transient_and_choice_prompt(cx: &mut TestAppContext) {
    test_context(cx);
    let editor = cx.new(Editor::new);

    editor.update(cx, |e, cx| {
        // 1. Remote TransientOpen renders locally and tracks remote ownership.
        e.handle_remote_server_msg(
            "box",
            ServerMsg::TransientOpen {
                transient_id: 9,
                buf_id: 4,
                title: "Magit".into(),
                sticky: false,
                columns: vec![WireTransientColumn {
                    title: Some("Changes".into()),
                    rows: vec![WireTransientRow {
                        key: "c".into(),
                        key_display: None,
                        label: "Commit".into(),
                        command: "magit-commit-popup".into(),
                        switch_state: None,
                    }],
                }],
            },
            cx,
        );
        let tv = e.transient_view().expect("transient should be open");
        assert_eq!(tv.title, "Magit");
        assert_eq!(tv.columns.len(), 1);
        assert_eq!(tv.columns[0].rows[0].command, "magit-commit-popup");
        assert_eq!(
            e.multiplexer_clients.active_remote_transient,
            Some(("box".into(), 9, 4))
        );

        // 2. Remote TransientClose closes local transient and clears state.
        e.handle_remote_server_msg("box", ServerMsg::TransientClose { transient_id: 9 }, cx);
        assert!(e.transient_view().is_none());
        assert!(e.multiplexer_clients.active_remote_transient.is_none());

        // 3. Remote PromptRequest { Choice, candidates } opens Helm locally.
        e.handle_remote_server_msg(
            "box",
            ServerMsg::PromptRequest {
                prompt_id: 12,
                buf_id: 4,
                kind: PromptKind::Choice,
                prompt: "Checkout: ".into(),
                initial: None,
                candidates: vec!["main".into(), "feat/ios".into()],
            },
            cx,
        );
        assert_eq!(e.helm_match_count(), 2);
        assert_eq!(
            e.multiplexer_clients.active_remote_prompt,
            Some(("box".into(), 12))
        );

        // Aborting Helm clears remote prompt tracking cleanly.
        e.helm_abort(cx);
        assert_eq!(e.helm_match_count(), 0);
        assert!(e.multiplexer_clients.active_remote_prompt.is_none());
    });
}

#[gpui::test]
fn remote_terminal_drop_uploads_and_pastes_via_multiplexer(cx: &mut TestAppContext) {
    use crate::multiplexer::protocol::UploadResponse;
    use crate::multiplexer::random_hex;
    use crate::multiplexer::server::{MultiplexerBackend, MultiplexerHub, stage_upload_in_dir};

    struct TermUploadTestBackend {
        uploads_dir: std::path::PathBuf,
        pastes: Arc<Mutex<Vec<(BufferId, String)>>>,
    }

    impl MultiplexerBackend for TermUploadTestBackend {
        fn session_id(&self) -> String {
            "term-drop-sess".into()
        }
        fn host_name(&self) -> String {
            "box".into()
        }
        fn cwd(&self) -> String {
            "/work".into()
        }
        fn list_buffers(&self) -> Vec<BufferSummary> {
            vec![BufferSummary {
                buf_id: 7,
                name: "*terminal*".into(),
                kind: BufferKind::Terminal,
                path: None,
                major_mode: "terminal".into(),
                modified: false,
                read_only: false,
                rev: 0,
                special_mode: None,
                size_hint: 0,
                command_running: false,
                has_unread: false,
            }]
        }
        fn subscribe(
            &self,
            _client_id: ClientId,
            buf_id: BufferId,
            _last_seen_rev: Option<u64>,
            _viewport: Option<ViewportHint>,
        ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
            if buf_id != 7 {
                return Err((ErrorCode::BufferNotFound, "missing".into()));
            }
            Ok(vec![ServerMsg::TermSnapshot {
                buf_id: 7,
                rev: 0,
                snapshot: WireTermSnapshot {
                    cols: 80,
                    rows: 24,
                    cursor_col: 0,
                    cursor_row: 0,
                    cursor_visible: true,
                    title: "agy".into(),
                    exited: false,
                    lines: vec![],
                    ..Default::default()
                },
            }])
        }
        fn read_buffer_bytes(
            &self,
            _buf_id: BufferId,
            _offset: usize,
            _len: usize,
        ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
            Err((ErrorCode::BufferNotFound, "not binary".into()))
        }
        fn read_blob(&self, _sha256: &str) -> Option<Vec<u8>> {
            None
        }
        fn stage_upload(
            &self,
            filename: &str,
            bytes: &[u8],
        ) -> Result<UploadResponse, (ErrorCode, String)> {
            stage_upload_in_dir(&self.uploads_dir, filename, bytes)
        }
        fn handle_client_msg(
            &self,
            _client_id: ClientId,
            _perms: &PeerPermissions,
            msg: ClientMsg,
        ) -> Vec<ServerMsg> {
            if let ClientMsg::TermPaste { buf_id, text } = msg {
                self.pastes.lock().unwrap().push((buf_id, text));
            }
            vec![]
        }
        fn handle_term_input(
            &self,
            _client_id: ClientId,
            _perms: &PeerPermissions,
            _buf_id: BufferId,
            _bytes: &[u8],
        ) {
        }
        fn on_client_disconnected(&self, _client_id: ClientId) {}
        fn log(&self, _line: String) {}
    }

    test_context(cx);
    let tmp = std::env::temp_dir().join(format!(
        "macros-e2e-term-drop-{}-{}",
        std::process::id(),
        random_hex(6).unwrap()
    ));
    let uploads_dir = tmp.join("server-uploads");
    let local_dir = tmp.join("local-dir");
    std::fs::create_dir_all(&local_dir).unwrap();
    let local_file = tmp.join("my shot.png");
    let file_bytes = b"\x89PNG\r\n\x1a\ndropped-from-client";
    std::fs::write(&local_file, file_bytes).unwrap();

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let pastes = Arc::new(Mutex::new(Vec::new()));
    let hub = Arc::new(MultiplexerHub::new());
    let server = MultiplexerServer::start(
        transport,
        AuthPolicy::Token {
            token: "drop-tok".into(),
            level: AccessLevel::Owner,
        },
        Arc::new(TermUploadTestBackend {
            uploads_dir: uploads_dir.clone(),
            pastes: pastes.clone(),
        }),
        hub,
    );

    let editor = cx.new(Editor::new);
    editor.update(cx, |e, cx| {
        e.multiplexer_connect(
            "box".into(),
            format!("https://127.0.0.1:{}", addr.port()),
            Some("drop-tok".into()),
            Some(fp.clone()),
            false,
            cx,
        );
    });

    // Wait until client connects and receives BufferList with `*terminal*`.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        ready = editor.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
        });
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready, "client did not connect to test multiplexer server");

    // Open the remote terminal buffer and wait for its TermSnapshot.
    editor.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("box", "*terminal*", cx);
    });
    let mut remote_tid = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        remote_tid = editor.read_with(cx, |e, _| e.active_running_terminal_id());
        if remote_tid.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let tid = remote_tid.expect("remote terminal should be active and running");

    // 1. Dropping a folder into the remote terminal does NOT open local dired.
    editor.update(cx, |e, cx| {
        assert!(e.terminal_drop_files(tid, std::slice::from_ref(&local_dir), cx));
        assert_eq!(e.active.name, "box:*terminal*");
    });

    // 2. Dropping a local file uploads it to the host and sends TermPaste with the host path.
    editor.update(cx, |e, cx| {
        assert!(e.terminal_drop_files(tid, std::slice::from_ref(&local_file), cx));
        assert_eq!(e.active.name, "box:*terminal*");
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut received = Vec::new();
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        received = pastes.lock().unwrap().clone();
        if !received.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(received.len(), 1, "expected one TermPaste after upload");
    assert_eq!(received[0].0, 7);

    let pasted_text = &received[0].1;
    #[cfg(not(windows))]
    let unescaped = pasted_text.replace(r"\ ", " ");
    #[cfg(windows)]
    let unescaped = pasted_text.trim_matches('"').to_string();
    let staged = std::path::PathBuf::from(&unescaped);
    let canon_uploads = std::fs::canonicalize(&uploads_dir).unwrap();
    assert!(
        staged.starts_with(&canon_uploads),
        "expected staged path under {}, got {pasted_text}",
        canon_uploads.display()
    );
    assert_eq!(
        staged.file_name().and_then(|n| n.to_str()),
        Some("my shot.png")
    );
    assert_eq!(std::fs::read(&staged).unwrap(), file_bytes);

    // Active buffer stayed on the remote terminal (did not open local file buffer).
    editor.update(cx, |e, cx| {
        assert_eq!(e.active.name, "box:*terminal*");
        e.multiplexer_disconnect("box", cx);
    });
    server.stop("test done");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn remote_terminal_parity_features_end_to_end(cx: &mut TestAppContext) {
    use crate::multiplexer::protocol::{
        UploadResponse, WireTermLinkTarget, WireTermModes, WireTermPromptMark, WireTermSearchMatch,
    };
    use crate::multiplexer::random_hex;
    use crate::multiplexer::server::{MultiplexerBackend, MultiplexerHub, stage_upload_in_dir};

    type RawInputsLog = Arc<Mutex<Vec<(BufferId, Vec<u8>)>>>;
    type MouseEventsLog = Arc<Mutex<Vec<(BufferId, u8, u8, usize, usize, u8)>>>;

    struct ParityBackend {
        hub: Arc<MultiplexerHub>,
        uploads_dir: std::path::PathBuf,
        pastes: Arc<Mutex<Vec<(BufferId, String)>>>,
        raw_inputs: RawInputsLog,
        mice: MouseEventsLog,
        focuses: Arc<Mutex<Vec<(BufferId, bool)>>>,
        spawned: Arc<Mutex<Vec<String>>>,
    }

    impl MultiplexerBackend for ParityBackend {
        fn session_id(&self) -> String {
            "parity-sess".into()
        }
        fn host_name(&self) -> String {
            "box".into()
        }
        fn cwd(&self) -> String {
            "/work".into()
        }
        fn list_buffers(&self) -> Vec<BufferSummary> {
            vec![BufferSummary {
                buf_id: 7,
                name: "*terminal*".into(),
                kind: BufferKind::Terminal,
                path: None,
                major_mode: "term-mode".into(),
                modified: false,
                read_only: false,
                rev: 0,
                special_mode: None,
                size_hint: 0,
                command_running: false,
                has_unread: false,
            }]
        }
        fn subscribe(
            &self,
            _client_id: ClientId,
            buf_id: BufferId,
            _last_seen_rev: Option<u64>,
            _viewport: Option<ViewportHint>,
        ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
            if buf_id == 7 {
                return Ok(vec![ServerMsg::TermSnapshot {
                    buf_id: 7,
                    rev: 0,
                    snapshot: WireTermSnapshot {
                        cols: 80,
                        rows: 24,
                        cursor_col: 5,
                        cursor_row: 0,
                        cursor_visible: true,
                        cursor_shape: 2, // Bar
                        title: "agy".into(),
                        exited: false,
                        lines: vec![WireTermRow {
                            row: 0,
                            runs: vec![crate::multiplexer::protocol::WireTermRun {
                                text: "hello world".into(),
                                fg_ansi: Some(1),
                                flags: 1 | 32,      // bold + strikethrough
                                underline_style: 3, // curly
                                has_hyperlink: true,
                                ..Default::default()
                            }],
                        }],
                        modes: WireTermModes {
                            application_cursor_keys: true,
                            bracketed_paste: true,
                            focus_events: true,
                            mouse_tracking: 2, // Normal
                            mouse_encoding: 1, // SGR
                            kitty_keyboard_flags: rustty::KittyKeyboardFlags::DISAMBIGUATE.bits(),
                            ..Default::default()
                        },
                        cwd: Some("/work/sub".into()),
                        scrollback_count: 25,
                        prompt_marks: vec![(0, WireTermPromptMark::Success)],
                        images: vec![],
                    },
                }]);
            }
            if buf_id == 8 {
                return Ok(vec![ServerMsg::TermSnapshot {
                    buf_id: 8,
                    rev: 0,
                    snapshot: WireTermSnapshot {
                        cols: 80,
                        rows: 24,
                        cursor_visible: true,
                        title: "shell-2".into(),
                        ..Default::default()
                    },
                }]);
            }
            Err((ErrorCode::BufferNotFound, "missing".into()))
        }
        fn read_buffer_bytes(
            &self,
            _buf_id: BufferId,
            _offset: usize,
            _len: usize,
        ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
            Err((ErrorCode::BufferNotFound, "not binary".into()))
        }
        fn read_blob(&self, _sha256: &str) -> Option<Vec<u8>> {
            None
        }
        fn stage_upload(
            &self,
            filename: &str,
            bytes: &[u8],
        ) -> Result<UploadResponse, (ErrorCode, String)> {
            stage_upload_in_dir(&self.uploads_dir, filename, bytes)
        }
        fn handle_client_msg(
            &self,
            _client_id: ClientId,
            _perms: &PeerPermissions,
            msg: ClientMsg,
        ) -> Vec<ServerMsg> {
            match msg {
                ClientMsg::TermPaste { buf_id, text } => {
                    self.pastes.lock().unwrap().push((buf_id, text));
                    vec![]
                }
                ClientMsg::TermMouse {
                    buf_id,
                    button,
                    kind,
                    col,
                    row,
                    modifiers,
                } => {
                    self.mice
                        .lock()
                        .unwrap()
                        .push((buf_id, button, kind, col, row, modifiers));
                    vec![]
                }
                ClientMsg::TermFocus { buf_id, focused } => {
                    self.focuses.lock().unwrap().push((buf_id, focused));
                    vec![]
                }
                ClientMsg::TermScroll {
                    buf_id,
                    req_id,
                    display_offset,
                } => vec![ServerMsg::TermScrollbackPage {
                    buf_id,
                    req_id,
                    display_offset,
                    scrollback_count: 25,
                    lines: vec![WireTermRow {
                        row: 0,
                        runs: vec![crate::multiplexer::protocol::WireTermRun {
                            text: "OLDER SCROLLBACK LINE".into(),
                            ..Default::default()
                        }],
                    }],
                    prompt_marks: vec![(0, WireTermPromptMark::Prompt)],
                }],
                ClientMsg::TermSearch {
                    buf_id,
                    req_id,
                    query,
                    ..
                } => vec![ServerMsg::TermSearchResults {
                    buf_id,
                    req_id,
                    scrollback_count: 25,
                    matches: if query == "OLDER" {
                        vec![WireTermSearchMatch {
                            line: 10,
                            start_col: 0,
                            length: 5,
                        }]
                    } else {
                        vec![]
                    },
                }],
                ClientMsg::TermPromptNav {
                    buf_id,
                    req_id,
                    direction,
                    ..
                } => {
                    if direction == 0 {
                        vec![ServerMsg::TermPromptNavResult {
                            buf_id,
                            req_id,
                            display_offset: None,
                            output: Some("line1\nline2".into()),
                            message: None,
                        }]
                    } else {
                        vec![ServerMsg::TermPromptNavResult {
                            buf_id,
                            req_id,
                            display_offset: Some(12),
                            output: None,
                            message: None,
                        }]
                    }
                }
                ClientMsg::TermResolveLink {
                    buf_id,
                    req_id,
                    row,
                    ..
                } => vec![ServerMsg::TermLinkResolved {
                    buf_id,
                    req_id,
                    row,
                    start_col: 0,
                    end_col: 10,
                    target: Some(WireTermLinkTarget::Url {
                        url: "https://example.com".into(),
                    }),
                }],
                ClientMsg::SpawnTerminal { directory, .. } => {
                    self.spawned
                        .lock()
                        .unwrap()
                        .push(directory.unwrap_or_default());
                    let summary = BufferSummary {
                        buf_id: 8,
                        name: "*terminal-2*".into(),
                        kind: BufferKind::Terminal,
                        path: None,
                        major_mode: "term-mode".into(),
                        modified: false,
                        read_only: false,
                        rev: 0,
                        special_mode: None,
                        size_hint: 0,
                        command_running: false,
                        has_unread: false,
                    };
                    self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                    vec![]
                }
                _ => vec![],
            }
        }
        fn handle_term_input(
            &self,
            _client_id: ClientId,
            _perms: &PeerPermissions,
            buf_id: BufferId,
            bytes: &[u8],
        ) {
            self.raw_inputs
                .lock()
                .unwrap()
                .push((buf_id, bytes.to_vec()));
        }
        fn on_client_disconnected(&self, _client_id: ClientId) {}
        fn log(&self, _line: String) {}
    }

    test_context(cx);
    let tmp = std::env::temp_dir().join(format!(
        "macros-e2e-term-parity-{}-{}",
        std::process::id(),
        random_hex(6).unwrap()
    ));
    let uploads_dir = tmp.join("uploads");
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let pastes = Arc::new(Mutex::new(Vec::new()));
    let raw_inputs = Arc::new(Mutex::new(Vec::new()));
    let mice = Arc::new(Mutex::new(Vec::new()));
    let focuses = Arc::new(Mutex::new(Vec::new()));
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let hub = Arc::new(MultiplexerHub::new());
    let server = MultiplexerServer::start(
        transport,
        AuthPolicy::Token {
            token: "parity-tok".into(),
            level: AccessLevel::Owner,
        },
        Arc::new(ParityBackend {
            hub: hub.clone(),
            uploads_dir: uploads_dir.clone(),
            pastes: pastes.clone(),
            raw_inputs: raw_inputs.clone(),
            mice: mice.clone(),
            focuses: focuses.clone(),
            spawned: spawned.clone(),
        }),
        hub.clone(),
    );

    let editor = cx.new(Editor::new);
    editor.update(cx, |e, cx| {
        e.blink.window_active = true;
        e.multiplexer_connect(
            "box".into(),
            format!("https://127.0.0.1:{}", addr.port()),
            Some("parity-tok".into()),
            Some(fp.clone()),
            false,
            cx,
        );
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if editor.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    editor.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("box", "*terminal*", cx);
    });
    let mut tid = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        tid = editor.read_with(cx, |e, _| {
            e.active_running_terminal_id().filter(|id| {
                e.multiplexer_clients
                    .remote_terminals
                    .get(id)
                    .is_some_and(|rt| rt.snapshot.scrollback_count == 25)
            })
        });
        if tid.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let tid = tid.expect("remote terminal snapshot should arrive");

    // #8 Rich styling & client ANSI palette theming + cursor shape + #10 OSC 7 CWD.
    editor.read_with(cx, |e, _| {
        let mut ansi = [0u32; 16];
        ansi[1] = 0xaa0000;
        ansi[9] = 0xff1111;
        let snap = e
            .terminal_snapshot(tid, 0xeeeeee, 0x111111, &ansi, true)
            .unwrap();
        assert_eq!(
            snap.cursor.unwrap().shape,
            crate::terminal::TermCursorShape::Bar
        );
        assert_eq!(snap.scrollback_count, 25);
        assert_eq!(
            snap.prompt_marks[0],
            Some(crate::terminal::TermPromptMark::Success)
        );
        assert_eq!(snap.cells[0].fg, 0xff1111); // bold_is_bright promoted ansi[1] -> ansi[9]
        assert_eq!(
            snap.cells[0].underline_style,
            crate::terminal::TermUnderline::Curly
        );
        assert!(snap.cells[0].strikethrough);
        assert!(snap.cells[0].has_hyperlink);
        let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
        assert_eq!(rt.snapshot.cwd.as_deref(), Some("/work/sub"));
    });

    // #3 Remote terminal selection & copy.
    editor.update(cx, |e, cx| {
        let rt = e
            .multiplexer_clients
            .remote_terminals
            .get_mut(&tid)
            .unwrap();
        rt.selection_start(0, 0, crate::terminal::Side::Left);
        rt.selection_update(0, 4, crate::terminal::Side::Right);
        assert!(e.terminal_copy(cx));
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("hello")
        );
    });

    // #2 Keyboard mode sync: DECCKM Up -> ESC O A, Kitty Shift+Enter -> CSI 13;2u.
    editor.update(cx, |e, cx| {
        e.terminal_send_key(
            tid,
            &rustty::KeyEvent::new(rustty::TerminalKey::Up, rustty::KeyModifiers::EMPTY),
            cx,
        );
        e.terminal_send_key(
            tid,
            &rustty::KeyEvent::new(rustty::TerminalKey::Enter, rustty::KeyModifiers::SHIFT),
            cx,
        );
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if raw_inputs.lock().unwrap().len() >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let got = raw_inputs.lock().unwrap();
        assert_eq!(got[0].1, b"\x1bOA");
        assert_eq!(got[1].1, b"\x1b[13;2u");
    }

    // #6 Mouse & focus forwarding.
    editor.update(cx, |e, _| {
        assert!(e.multiplexer_client_send_term_mouse(
            tid,
            rustty::MouseButton::Left,
            rustty::MouseEventKind::Press,
            3,
            2,
            rustty::KeyModifiers::EMPTY,
        ));
        e.last_focused_terminal = None;
        e.sync_terminal_focus();
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if !mice.lock().unwrap().is_empty() && !focuses.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(mice.lock().unwrap()[0], (7, 0, 0, 3, 2, 0));
    assert_eq!(focuses.lock().unwrap()[0], (7, true));

    // #4 Remote scrollback & #10 OSC 133 copy output & #7 Remote link resolve.
    editor.update(cx, |e, cx| {
        e.terminal_scroll(tid, 5, cx);
        e.terminal_copy_last_output(cx);
        assert!(e.multiplexer_client_resolve_term_link(tid, 0, 2, false));
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let done = editor.read_with(cx, |e, _| {
            let scrolled = e
                .multiplexer_clients
                .remote_terminals
                .get(&tid)
                .is_some_and(|rt| rt.scrolled_lines.is_some());
            let hovered = e.terminal_hover.is_some();
            scrolled && hovered
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    editor.read_with(cx, |e, cx| {
        let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
        assert_eq!(rt.display_offset, 5);
        assert_eq!(rt.active_lines()[0].runs[0].text, "OLDER SCROLLBACK LINE");
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("line1\nline2")
        );
        assert!(matches!(
            e.terminal_hover.as_ref().map(|h| &h.target),
            Some(crate::terminal::TermLinkTarget::Url(u)) if u == "https://example.com"
        ));
    });

    // Streaming TermOutput with increased scrollback_count keeps scrolled-up
    // remote display_offset anchored instead of drifting down on the next scroll.
    hub.broadcast_to_subscribers(
        7,
        ServerMsg::TermOutput {
            buf_id: 7,
            rev: 2,
            title: None,
            exited: false,
            delta: WireTermDelta {
                cols: 40,
                rows: 10,
                dirty_rows: Vec::new(),
                cursor_col: 0,
                cursor_row: 0,
                cursor_visible: true,
                cursor_shape: 0,
                modes: WireTermModes::default(),
                scrollback_count: 30,
                cwd: None,
                prompt_marks: None,
                images: None,
            },
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let anchored = editor.read_with(cx, |e, _| {
            e.multiplexer_clients
                .remote_terminals
                .get(&tid)
                .is_some_and(|rt| rt.display_offset == 10 && rt.snapshot.scrollback_count == 30)
        });
        if anchored {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    editor.read_with(cx, |e, _| {
        let rt = e.multiplexer_clients.remote_terminals.get(&tid).unwrap();
        assert_eq!(rt.snapshot.scrollback_count, 30);
        assert_eq!(rt.display_offset, 10);
        assert_eq!(rt.active_lines()[0].runs[0].text, "OLDER SCROLLBACK LINE");
    });

    // #5 OSC 52 clipboard broadcast from host -> client clipboard.
    hub.broadcast_to_subscribers(
        7,
        ServerMsg::TermClipboard {
            buf_id: 7,
            selection: "c".into(),
            text: "osc52-from-server".into(),
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if cx.read_from_clipboard().and_then(|c| c.text()).as_deref() == Some("osc52-from-server") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("osc52-from-server")
    );

    // #1 Clipboard image paste uploads PNG and pastes staged remote path.
    editor.update(cx, |e, cx| {
        e.terminal_paste_image(
            tid,
            gpui::ImageFormat::Png,
            b"\x89PNG\r\n\x1a\nclip-shot".to_vec(),
            cx,
        );
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if !pastes.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let pasted_img_path = pastes.lock().unwrap()[0].1.clone();
    assert!(pasted_img_path.ends_with(".png"), "{pasted_img_path}");
    assert_eq!(
        std::fs::read(&pasted_img_path).unwrap(),
        b"\x89PNG\r\n\x1a\nclip-shot"
    );

    // #9 SpawnTerminal from client opens the new remote terminal buffer.
    editor.update(cx, |e, cx| {
        e.multiplexer_spawn_remote_terminal("box", None, cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if editor.read_with(cx, |e, _| e.active.name == "box:*terminal-2*") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    editor.update(cx, |e, cx| {
        assert_eq!(e.active.name, "box:*terminal-2*");
        assert_eq!(spawned.lock().unwrap()[0], "/work/sub");
        e.multiplexer_disconnect("box", cx);
    });

    server.stop("test done");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn remote_terminal_magit_opens_remote_repo_without_stealing_host_focus(cx: &mut TestAppContext) {
    test_context(cx);
    let repo_root = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let repo_sub = format!("{repo_root}/src");
    let non_repo = std::env::temp_dir().join(format!(
        "macros-e2e-non-repo-{}-{}",
        std::process::id(),
        crate::multiplexer::random_hex(6).unwrap()
    ));
    std::fs::create_dir_all(&non_repo).unwrap();
    let non_repo_s = non_repo.to_string_lossy().into_owned();

    let host = cx.new(Editor::new);
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();

    host.update(cx, |e, cx| {
        // Register a lightweight `magit-status-in` stub on the host so the
        // test runs fast without shelling out to `git` in CI, while still
        // exercising real `gix::discover`, `multiplexer_eval_and_intercept`,
        // `render-buffer "*magit*"`, host focus restoration, and wire sync.
        e.script
            .eval(
                r#"(define *test-magit-opened-dir* "")
                   (define (magit-status-in dir)
                     (set! *test-magit-opened-dir* dir)
                     (render-buffer "*magit*" "magit-status"
                       (string-append "Head: main\nRepo: " dir "\n")
                       (list (list 0 "magit-section-heading"))))"#,
            )
            .unwrap();
        e.switch_to_doc(make_document("host.rs".into(), None, "fn host() {}"));
        e.start_multiplexer_host(
            transport,
            AuthPolicy::Token {
                token: "magit-tok".into(),
                level: AccessLevel::Owner,
            },
            "box".into(),
            cx,
        );
    });

    let client = cx.new(Editor::new);
    client.update(cx, |e, cx| {
        e.multiplexer_connect(
            "box".into(),
            format!("https://127.0.0.1:{}", addr.port()),
            Some("magit-tok".into()),
            Some(fp.clone()),
            false,
            cx,
        );
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| c.connected)
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(client.read_with(cx, |e, _| {
        e.multiplexer_clients
            .connections
            .get("box")
            .is_some_and(|c| c.connected)
    }));

    // Simulate an active remote terminal on `box` whose live OSC 7 CWD is
    // inside a subdirectory of a real git repository (`repo_sub`).
    client.update(cx, |e, cx| {
        let mut doc = make_document("box:*terminal*".into(), None, "");
        doc.remote = Some(Box::new(multiplexer_client::RemoteDocHandle {
            host_alias: "box".into(),
            remote_buf_id: 99,
            remote_name: "*terminal*".into(),
            kind: BufferKind::Terminal,
            rev: 0,
            inflight: None,
            pending: vec![],
            remote_peers: vec![],
            disconnected: false,
            suppress_send: false,
            last_sent_scroll: None,
        }));
        let tid = multiplexer_client::REMOTE_TERM_ID_BIT | doc.id;
        e.multiplexer_clients.remote_terminals.insert(
            tid,
            multiplexer_client::RemoteTerminalState::new(
                tid,
                "box:*terminal*".into(),
                "box".into(),
                99,
                WireTermSnapshot {
                    cols: 80,
                    rows: 24,
                    cursor_visible: true,
                    cwd: Some(repo_sub.clone()),
                    ..Default::default()
                },
            ),
        );
        e.switch_to_doc(doc);
        e.multiplexer_open_remote_magit("box", None, cx);
    });

    // Wait until client receives `box:*magit*` AND its rendered TextSnapshot.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let got = client.read_with(cx, |e, _| {
            e.active.name == "box:*magit*" && e.active.buffer.full_text().contains("Head: main")
        });
        if got {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    client.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "box:*magit*");
        let text = e.active.buffer.full_text();
        assert!(
            text.contains("Head: main"),
            "unexpected magit text: {text:?} (status={:?})",
            e.status
        );
        assert!(
            text.contains(&repo_root),
            "expected repo root {repo_root} in {text}"
        );
        assert_eq!(
            e.active.line_faces.get(&0).map(|s| s.as_str()),
            Some("magit-section-heading")
        );
    });

    // Host's active buffer stayed on `host.rs` (never stolen by remote Magit!).
    host.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "host.rs");
        let opened = e
            .script
            .eval("*test-magit-opened-dir*")
            .unwrap()
            .value
            .unwrap();
        assert_eq!(
            std::fs::canonicalize(opened.trim_matches('"')).unwrap(),
            std::path::PathBuf::from(&repo_root)
        );
    });

    // Non-git directory returns "Not inside a git repository" and keeps
    // client on `box:*terminal*`.
    client.update(cx, |e, cx| {
        e.switch_to_buffer("box:*terminal*", cx);
        for rt in e.multiplexer_clients.remote_terminals.values_mut() {
            rt.snapshot.cwd = Some(non_repo_s.clone());
        }
        e.multiplexer_open_remote_magit("box", None, cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| e.status.contains("Not inside a git repository")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    client.update(cx, |e, cx| {
        assert_eq!(e.active.name, "box:*terminal*");
        assert!(
            e.status.contains("Not inside a git repository"),
            "expected error status, got {:?}",
            e.status
        );
        e.multiplexer_disconnect("box", cx);
    });
    host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
    let _ = std::fs::remove_dir_all(&non_repo);
}

fn tiny_test_png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([r, g, b, 255]));
    let mut cursor = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .unwrap();
    cursor.into_inner()
}

#[gpui::test]
fn remote_writer_saved_buffer_image_upload_dedup_and_blob_fetch(cx: &mut TestAppContext) {
    test_context(cx);
    let tmp = std::env::temp_dir().join(format!("macros-mux-prose-saved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let blog_dir = tmp.join("blog");
    let client_dir = tmp.join("client-desktop");
    std::fs::create_dir_all(&blog_dir).unwrap();
    std::fs::create_dir_all(&client_dir).unwrap();

    let post_path = blog_dir.join("post.md");
    std::fs::write(&post_path, "# Draft\n\nIntro paragraph.\n").unwrap();
    let png_a = tiny_test_png(240, 80, 30);
    let png_b = tiny_test_png(30, 120, 240);
    let local_png_a = client_dir.join("chart.png");
    std::fs::write(&local_png_a, &png_a).unwrap();

    let host = cx.new(Editor::new);
    let client = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let url = format!("https://localhost:{}", addr.port());

    let post_buf_id = host.update(cx, |e, cx| {
        let mut doc = make_document(
            "post.md".into(),
            Some(post_path.clone()),
            "# Draft\n\nIntro paragraph.\n",
        );
        let mut pdoc = super::prosebuf::ProseDoc::new(
            "markdown".into(),
            Some("markdown".into()),
            crate::prose::ProseView::default(),
        );
        pdoc.sync("# Draft\n\nIntro paragraph.\n");
        doc.prose = Some(Box::new(pdoc));
        doc.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new("prose-mode"));
        let id = doc.id;
        e.switch_to_doc(doc);
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-rw".into(),
                level: AccessLevel::ReadWrite,
            },
            "workstation".into(),
            cx,
        );
        id
    });

    // Connect client Editor and open the remote Writer buffer.
    client.update(cx, |e, cx| {
        e.multiplexer_connect(
            "box".into(),
            url.clone(),
            Some("t-rw".into()),
            Some(fp.clone()),
            false,
            cx,
        );
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| {
                    c.connected && c.remote_buffers.iter().any(|b| b.buf_id == post_buf_id)
                })
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    client.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("box", "post.md", cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| {
            e.active.name == "box:post.md"
                && e.active.prose.is_some()
                && e.active.buffer.full_text().contains("Intro paragraph.")
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Drop a client-local PNG onto the remote Writer buffer.
    client.update(cx, |e, cx| {
        let end = e.active.buffer.len();
        e.move_to(end, cx);
        e.prose_drop_images(&[&local_png_a], None, cx);
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let synced_on_host = host.read_with(cx, |e, _| {
            e.doc_by_id(post_buf_id)
                .is_some_and(|d| d.buffer.full_text().contains("![](assets/chart.png)"))
        });
        let cached_on_client = client.read_with(cx, |e, _| {
            e.active.prose_remote_blobs.contains_key("assets/chart.png")
                && e.active
                    .buffer
                    .full_text()
                    .contains("![](assets/chart.png)")
        });
        if synced_on_host && cached_on_client {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Host placed the image beside post.md in blog/assets/chart.png.
    let placed = blog_dir.join("assets/chart.png");
    assert!(placed.exists(), "expected {} on host", placed.display());
    assert_eq!(std::fs::read(&placed).unwrap(), png_a);

    // Client inserted clean relative Markdown and warmed its remote blob cache.
    client.read_with(cx, |e, _| {
        assert!(
            e.active
                .buffer
                .full_text()
                .contains("![](assets/chart.png)")
        );
        let cached = e
            .active
            .prose_remote_blobs
            .get("assets/chart.png")
            .expect("client should map assets/chart.png to cached blob");
        assert_eq!(std::fs::read(cached).unwrap(), png_a);
    });

    // Direct HTTP verification on background thread (while GPUI pumps host requests):
    // 1) Duplicate identical upload reuses assets/chart.png.
    // 2) Different bytes with same filename gets assets/chart-2.png.
    // 3) Host serves blob bytes at GET /v1/blobs/{sha256}.
    // 4) Non-image extension on ?buf_id=... is rejected with 400.
    let url_c = url.clone();
    let fp_c = fp.clone();
    let png_a_c = png_a.clone();
    let png_b_c = png_b.clone();
    let http_thread = std::thread::spawn(move || {
        let dup = crate::multiplexer::client::upload_buffer_image(
            &url_c,
            Some("t-rw"),
            Some(&fp_c),
            post_buf_id,
            "chart.png",
            &png_a_c,
        )
        .unwrap();
        assert_eq!(dup.markdown_src.as_deref(), Some("assets/chart.png"));
        assert!(!dup.staged);

        let diff = crate::multiplexer::client::upload_buffer_image(
            &url_c,
            Some("t-rw"),
            Some(&fp_c),
            post_buf_id,
            "chart.png",
            &png_b_c,
        )
        .unwrap();
        assert_eq!(diff.markdown_src.as_deref(), Some("assets/chart-2.png"));
        assert!(!diff.staged);

        let fetched =
            crate::multiplexer::client::fetch_blob(&url_c, Some("t-rw"), Some(&fp_c), &diff.sha256)
                .unwrap();
        assert_eq!(fetched, png_b_c);

        let bad = crate::multiplexer::client::upload_buffer_image(
            &url_c,
            Some("t-rw"),
            Some(&fp_c),
            post_buf_id,
            "main.rs",
            b"fn main() {}",
        );
        assert!(bad.is_err(), "non-image extension must be rejected");
    });
    while !http_thread.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    http_thread.join().unwrap();

    assert_eq!(
        std::fs::read(blog_dir.join("assets/chart-2.png")).unwrap(),
        png_b
    );

    client.update(cx, |e, cx| e.multiplexer_disconnect("box", cx));
    host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn remote_writer_unsaved_buffer_stages_image_and_relocates_on_save_as(cx: &mut TestAppContext) {
    test_context(cx);
    let tmp = std::env::temp_dir().join(format!("macros-mux-prose-unsaved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let uploads_dir = tmp.join("host-uploads");
    let blog_dir = tmp.join("blog");
    let client_dir = tmp.join("client-desktop");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    std::fs::create_dir_all(&blog_dir).unwrap();
    std::fs::create_dir_all(&client_dir).unwrap();

    let png_bytes = tiny_test_png(40, 200, 110);
    let local_png = client_dir.join("diagram.png");
    std::fs::write(&local_png, &png_bytes).unwrap();
    let final_doc_path = blog_dir.join("final.md");

    let host = cx.new(Editor::new);
    let client = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();
    let url = format!("https://localhost:{}", addr.port());

    let draft_buf_id = host.update(cx, |e, cx| {
        // Create an UNSAVED Writer buffer (`path: None`).
        e.prose_open_buffer("untitled.md".into(), "# Notes\n".into(), cx);
        let id = e.active.id;
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-owner".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        if let Some(h) = &e.multiplexer_host {
            h.sync.lock().unwrap().uploads_dir_override = Some(uploads_dir.clone());
        }
        id
    });

    client.update(cx, |e, cx| {
        e.multiplexer_connect(
            "box".into(),
            url.clone(),
            Some("t-owner".into()),
            Some(fp.clone()),
            false,
            cx,
        );
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("box")
                .is_some_and(|c| {
                    c.connected && c.remote_buffers.iter().any(|b| b.buf_id == draft_buf_id)
                })
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    client.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("box", "untitled.md", cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        if client.read_with(cx, |e, _| {
            e.active.name == "box:untitled.md"
                && e.active.prose.is_some()
                && e.active.buffer.full_text().contains("# Notes")
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // 1. Drop local PNG onto the unsaved remote Writer buffer → stages under host uploads_dir.
    client.update(cx, |e, cx| {
        let end = e.active.buffer.len();
        e.move_to(end, cx);
        e.prose_drop_images(&[&local_png], None, cx);
    });

    let uploads_canon = std::fs::canonicalize(&uploads_dir).unwrap();
    let uploads_prefix = uploads_canon.to_string_lossy().into_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let host_has_staged = host.read_with(cx, |e, _| {
            e.doc_by_id(draft_buf_id).is_some_and(|d| {
                let t = d.buffer.full_text();
                t.contains(&uploads_prefix) && t.contains("diagram.png")
            })
        });
        let client_has_staged = client.read_with(cx, |e, _| {
            let t = e.active.buffer.full_text();
            t.contains(&uploads_prefix) && t.contains("diagram.png")
        });
        if host_has_staged && client_has_staged {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Type alt text inside `![|](staged_path)` on client, then SaveAs via `write_file`.
    client.update(cx, |e, cx| {
        let p = e.point();
        e.edit(p..p, "System");
        assert!(
            e.active.buffer.full_text().contains("![System]("),
            "expected alt text inside image block, got: {:?}",
            e.active.buffer.full_text()
        );
        e.write_file(&final_doc_path.to_string_lossy(), true, cx);
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let saved_on_disk = final_doc_path.exists()
            && std::fs::read_to_string(&final_doc_path)
                .unwrap_or_default()
                .contains("![System](assets/diagram.png)");
        let client_rewritten = client.read_with(cx, |e, _| {
            e.active
                .buffer
                .full_text()
                .contains("![System](assets/diagram.png)")
                && e.active
                    .prose_remote_blobs
                    .contains_key("assets/diagram.png")
        });
        if saved_on_disk && client_rewritten {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Verify disk contents, relocated image, and host cleanup of staged copy.
    let disk_md = std::fs::read_to_string(&final_doc_path).unwrap();
    assert!(
        disk_md.contains("![System](assets/diagram.png)"),
        "saved file should contain rewritten relative path with preserved alt text, got:\n{disk_md}"
    );
    assert!(
        !disk_md.contains(&uploads_prefix),
        "staged upload path should be completely rewritten"
    );
    let relocated = blog_dir.join("assets/diagram.png");
    assert!(
        relocated.exists(),
        "expected relocated image at {}",
        relocated.display()
    );
    assert_eq!(std::fs::read(&relocated).unwrap(), png_bytes);

    client.read_with(cx, |e, _| {
        assert!(
            e.active
                .buffer
                .full_text()
                .contains("![System](assets/diagram.png)")
        );
        assert!(
            e.active
                .prose_remote_blobs
                .contains_key("assets/diagram.png"),
            "client remote blob map should be updated to assets/diagram.png"
        );
    });

    client.update(cx, |e, cx| e.multiplexer_disconnect("box", cx));
    host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn gui_host_terminal_resize_handoff_does_not_clobber_remote_client(cx: &mut gpui::TestAppContext) {
    test_context(cx);
    let host = cx.new(Editor::new);
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

    let (buf_id, tid) = host.update(cx, |e, cx| {
        e.make_terminal(
            crate::script::MakeTerminalArgs {
                id: 901,
                name: "*handoff-term*".into(),
                program: String::new(),
                args: Vec::new(),
                directory: String::new(),
                env: Default::default(),
            },
            cx,
        );
        let tid = e
            .active_terminal_id()
            .expect("expected local terminal to open");
        let buf_id = e.active.id;
        // Desktop layout measures the terminal pane at 120x40.
        assert!(e.terminal_resize_fit(tid, 120, 40, 8, 16));
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-owner".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        (buf_id, tid)
    });

    let owner = PeerPermissions::for_level(AccessLevel::Owner);
    host.update(cx, |e, cx| {
        // 1. Remote iOS client resizes terminal to 48x22.
        e.multiplexer_handle_client_msg(
            7,
            &owner,
            ClientMsg::TermResize {
                buf_id,
                cols: 48,
                rows: 22,
            },
            cx,
        );
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 48,
                screen_lines: 22,
            }
        );

        // 2. Desktop GUI redraws at unchanged 120x40 -> MUST NOT clobber 48x22!
        assert!(!e.terminal_resize_fit(tid, 120, 40, 8, 16));
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 48,
                screen_lines: 22,
            }
        );

        // 3. Desktop user types locally -> hands PTY size back to 120x40.
        e.terminal_input(tid, b"x".to_vec(), cx);
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 120,
                screen_lines: 40,
            }
        );

        // 4. Remote iOS client focuses/types -> reclaims 48x22.
        e.multiplexer_handle_client_msg(
            7,
            &owner,
            ClientMsg::TermFocus {
                buf_id,
                focused: true,
            },
            cx,
        );
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 48,
                screen_lines: 22,
            }
        );

        // 5. Remote iOS client disconnects -> hands PTY size back to desktop 120x40.
        e.handle_multiplexer_host_request(MultiplexerHostRequest::ClientDisconnected(7), cx);
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 120,
                screen_lines: 40,
            }
        );

        e.stop_multiplexer_host("test done", cx);
    });
}

#[gpui::test]
fn gui_host_streams_opt_in_syntax_highlights_and_theme_palette(cx: &mut gpui::TestAppContext) {
    use crate::multiplexer::transport::local_https::client_tls_config;
    use ::net::ws;
    use rustls::pki_types::ServerName;
    use rustls::{ClientConnection, StreamOwned};
    use std::net::TcpStream;

    test_context(cx);
    let host = cx.new(Editor::new);
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();

    let rust_buf_id = host.update(cx, |e, cx| {
        cx.update_global::<crate::theme::Theme, ()>(|t, _| {
            t.set_active_name("macros-dark");
            t.set("background", crate::theme::rgb(0x18181a));
            t.set("foreground", crate::theme::rgb(0xd8dee9));
            t.set("keyword", crate::theme::rgb(0x83d6c5));
        });
        e.active.name = "lib.rs".into();
        e.active.modes = crate::mode::ModeStack::with_major(
            crate::mode::Mode::new("rust").with_language("rust"),
        );
        e.active.highlighter = highlights::Highlighter::for_language("rust");
        let end = e.active.buffer.len();
        e.edit(0..end, "fn add(a: i32) -> i32 { a + 1 }\n");
        e.parse_full();
        let id = e.active.id;
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-owner".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        id
    });

    let connect_raw = move |name: &str, caps: Vec<String>| {
        let tls_cfg = client_tls_config(Some(&fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn =
            ClientConnection::new(tls_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let mut ws = ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", "Bearer t-owner")],
            tls,
            None,
        )
        .unwrap();
        let hello = serde_json::to_string(&ClientMsg::Hello {
            protocol_min: 1,
            protocol_max: 1,
            client_name: name.into(),
            capabilities: caps,
        })
        .unwrap();
        ws.send(ws::Message::Text(hello)).unwrap();
        ws
    };

    // Run background WS handshake/reads on a helper thread so GPUI foreground stays responsive.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let ios_thread = std::thread::spawn(move || {
        let read_msg = |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>| -> Result<ServerMsg, String> {
            let frame = ws.read().map_err(|e| format!("ws read: {e}"))?;
            let txt = frame.to_text().map_err(|e| format!("ws text: {e}"))?;
            serde_json::from_str::<ServerMsg>(txt).map_err(|e| format!("json: {e}"))
        };

        let mut ios = connect_raw("ios", vec!["syntax_highlights".into(), "theme".into()]);
        let mut desktop = connect_raw("desktop", vec![]);

        // 1. Both receive Welcome; host advertises syntax_highlights & theme.
        let w_ios = read_msg(&mut ios)?;
        match w_ios {
            ServerMsg::Welcome { capabilities, .. } => {
                if !capabilities.iter().any(|c| c == "syntax_highlights")
                    || !capabilities.iter().any(|c| c == "theme")
                {
                    return Err(format!("missing capabilities: {capabilities:?}"));
                }
            }
            other => return Err(format!("expected Welcome for ios, got {other:?}")),
        }
        let w_desktop = read_msg(&mut desktop)?;
        if !matches!(w_desktop, ServerMsg::Welcome { .. }) {
            return Err(format!("expected Welcome for desktop, got {w_desktop:?}"));
        }

        // 2. iOS immediately receives ThemePalette; desktop does not.
        let t_ios = read_msg(&mut ios)?;
        match t_ios {
            ServerMsg::ThemePalette { theme } => {
                if theme.name.as_deref() != Some("macros-dark")
                    || theme.faces.get("keyword").and_then(|f| f.fg.as_deref()) != Some("#83d6c5")
                {
                    return Err(format!("unexpected initial theme: {theme:?}"));
                }
            }
            other => return Err(format!("expected ThemePalette for ios, got {other:?}")),
        }

        // 3. Subscribe both to `lib.rs`.
        let sub = serde_json::to_string(&ClientMsg::Subscribe {
            buf_id: rust_buf_id,
            last_seen_rev: None,
            viewport: None,
        })
        .unwrap();
        ios.send(ws::Message::Text(sub.clone())).unwrap();
        desktop.send(ws::Message::Text(sub)).unwrap();

        let snap_ios = read_msg(&mut ios)?;
        if !matches!(snap_ios, ServerMsg::TextSnapshot { .. }) {
            return Err(format!("expected TextSnapshot for ios, got {snap_ios:?}"));
        }
        let hl_ios = read_msg(&mut ios)?;
        match hl_ios {
            ServerMsg::SyntaxHighlights {
                buf_id,
                spans,
                language,
                ..
            } => {
                if buf_id != rust_buf_id
                    || language.as_deref() != Some("rust")
                    || !spans.iter().any(|s| s.face == "keyword")
                {
                    return Err(format!(
                        "unexpected highlights: {spans:?} lang={language:?}"
                    ));
                }
            }
            other => return Err(format!("expected SyntaxHighlights for ios, got {other:?}")),
        }

        // Desktop receives TextSnapshot and then immediately Pong (no ThemePalette, no SyntaxHighlights).
        let snap_desktop = read_msg(&mut desktop)?;
        if !matches!(snap_desktop, ServerMsg::TextSnapshot { .. }) {
            return Err(format!(
                "expected TextSnapshot for desktop, got {snap_desktop:?}"
            ));
        }
        desktop
            .send(ws::Message::Text(
                serde_json::to_string(&ClientMsg::Ping { seq: 42 }).unwrap(),
            ))
            .unwrap();
        let pong = read_msg(&mut desktop)?;
        if pong != (ServerMsg::Pong { seq: 42 }) {
            return Err(format!(
                "expected Pong for desktop (no extra frames), got {pong:?}"
            ));
        }

        // 4. Signal main test thread to mutate host theme + text, then verify live updates.
        let _ = done_tx.send(Ok(()));

        let mut got_updated_theme = false;
        let mut got_updated_hl = false;
        while !(got_updated_theme && got_updated_hl) {
            match read_msg(&mut ios)? {
                ServerMsg::ThemePalette { theme } => {
                    if theme.faces.get("keyword").and_then(|f| f.fg.as_deref()) == Some("#ff00aa") {
                        got_updated_theme = true;
                    }
                }
                ServerMsg::SyntaxHighlights { spans, .. } => {
                    if spans.iter().any(|s| s.face == "comment") {
                        got_updated_hl = true;
                    }
                }
                ServerMsg::TextDelta { .. } => {}
                other => {
                    return Err(format!("unexpected live message on ios: {other:?}"));
                }
            }
        }

        let _ = ios.close();
        let _ = desktop.close();
        Ok(())
    });

    // Pump GPUI foreground while phase 1..3 run.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        match done_rx.try_recv() {
            Ok(Ok(())) => break,
            Ok(Err(e)) => panic!("ws client phase 1 failed: {e}"),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let res = ios_thread.join().unwrap();
                panic!("ws client thread exited early: {res:?}");
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for initial highlights/theme handshake"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    // Phase 4: mutate host theme face + edit Rust buffer on foreground.
    host.update(cx, |e, cx| {
        e.apply_command(
            EditorCommand::SetFace("keyword".into(), "#ff00aa".into()),
            cx,
        );
        e.edit(0..0, "// header\n");
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ios_thread.is_finished() {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for live theme/highlight broadcasts"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    ios_thread.join().unwrap().unwrap();

    host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
}

#[gpui::test]
fn gui_host_supports_mobile_duo_redo_commands_directory_suspend_and_term_notifications(
    cx: &mut gpui::TestAppContext,
) {
    use crate::multiplexer::protocol::BatchSubscribeItem;
    use crate::multiplexer::transport::local_https::client_tls_config;
    use ::net::ws;
    use rustls::pki_types::ServerName;
    use rustls::{ClientConnection, StreamOwned};
    use std::net::TcpStream;

    test_context(cx);
    let tmp = std::env::temp_dir().join(format!(
        "macros-gui-mobile-{}",
        crate::multiplexer::random_hex(6).unwrap()
    ));
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::write(tmp.join("README.md"), "# Duo\n").unwrap();
    std::fs::write(tmp.join(".env"), "TOP_SECRET=1\n").unwrap();

    let host = cx.new(Editor::new);
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let addr = transport.local_addr();
    let fp = transport.cert_fingerprint().unwrap();

    let (code_buf_id, term_buf_id, tid) = host.update(cx, |e, cx| {
        e.process_cwd = tmp.to_string_lossy().into_owned();
        e.active.name = "app.rs".into();
        e.active.modes = crate::mode::ModeStack::with_major(
            crate::mode::Mode::new("rust").with_language("rust"),
        );
        e.keymap.define("rust", "C-c C-t", "(rust-test)");
        e.script
            .eval(
                r#"(begin (register-command-impl "magit") (register-command-impl "magit-status"))"#,
            )
            .unwrap();
        e.active.highlighter = highlights::Highlighter::for_language("rust");
        let end = e.active.buffer.len();
        e.edit(0..end, "fn main() {}\n");
        e.parse_full();
        let code_id = e.active.id;

        e.make_terminal(
            crate::script::MakeTerminalArgs {
                id: 902,
                name: "*duo-term*".into(),
                program: String::new(),
                args: Vec::new(),
                directory: String::new(),
                env: Default::default(),
            },
            cx,
        );
        let tid = e
            .active_terminal_id()
            .expect("expected local terminal to open");
        let term_id = e.active.id;
        assert!(e.terminal_resize_fit(tid, 120, 40, 8, 16));

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-owner".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        (code_id, term_id, tid)
    });

    let (phase1_tx, phase1_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let (phase2_tx, phase2_rx) = std::sync::mpsc::channel::<()>();
    let (phase3_tx, phase3_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let (phase4_tx, phase4_rx) = std::sync::mpsc::channel::<()>();

    let ws_thread = std::thread::spawn(move || {
        let tls_cfg = client_tls_config(Some(&fp)).unwrap();
        let sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn =
            ClientConnection::new(tls_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let tls = StreamOwned::new(conn, sock);
        let mut ws = ws::client_with_config(
            &format!("wss://localhost:{}/v1/multiplexer", addr.port()),
            &[("Authorization", "Bearer t-owner")],
            tls,
            None,
        )
        .unwrap();

        let send_msg = |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>,
                        msg: &ClientMsg| {
            ws.send(ws::Message::Text(serde_json::to_string(msg).unwrap()))
                .unwrap();
        };
        let read_msg =
            |ws: &mut ws::WebSocket<StreamOwned<ClientConnection, TcpStream>>| -> Result<ServerMsg, String> {
                let frame = ws.read().map_err(|e| format!("ws read: {e}"))?;
                let txt = frame.to_text().map_err(|e| format!("ws text: {e}"))?;
                serde_json::from_str::<ServerMsg>(txt).map_err(|e| format!("json: {e}"))
            };

        send_msg(
            &mut ws,
            &ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "iphone-duo".into(),
                capabilities: vec![
                    "syntax_highlights".into(),
                    "term_notifications".into(),
                    "redo".into(),
                    "commands".into(),
                    "directory".into(),
                    "suspend_resume".into(),
                    "batch_subscribe".into(),
                ],
            },
        );

        // 1. Welcome advertises all mobile capabilities.
        match read_msg(&mut ws)? {
            ServerMsg::Welcome { capabilities, .. } => {
                for cap in [
                    "redo",
                    "term_notifications",
                    "commands",
                    "directory",
                    "suspend_resume",
                    "batch_subscribe",
                ] {
                    if !capabilities.iter().any(|c| c == cap) {
                        return Err(format!("missing capability {cap}: {capabilities:?}"));
                    }
                }
            }
            other => return Err(format!("expected Welcome, got {other:?}")),
        }

        // 2. BatchSubscribe subscribes to both unfolded Duo panes in one frame.
        send_msg(
            &mut ws,
            &ClientMsg::BatchSubscribe {
                buffers: vec![
                    BatchSubscribeItem {
                        buf_id: code_buf_id,
                        last_seen_rev: None,
                        viewport: None,
                    },
                    BatchSubscribeItem {
                        buf_id: term_buf_id,
                        last_seen_rev: None,
                        viewport: None,
                    },
                ],
            },
        );
        let mut got_text = false;
        let mut got_hl = false;
        let mut got_term = false;
        while !(got_text && got_hl && got_term) {
            match read_msg(&mut ws)? {
                ServerMsg::TextSnapshot { buf_id, .. } if buf_id == code_buf_id => {
                    got_text = true;
                }
                ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                    got_hl = true;
                }
                ServerMsg::TermSnapshot { buf_id, .. } if buf_id == term_buf_id => {
                    got_term = true;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected batch sub msg: {other:?}")),
            }
        }

        // 3. ListCommands for `app.rs` puts mode-bound `rust-test` first with key `C-c C-t`.
        send_msg(
            &mut ws,
            &ClientMsg::ListCommands {
                req_id: 1,
                buf_id: Some(code_buf_id),
                query: Some("rust-test".into()),
            },
        );
        loop {
            match read_msg(&mut ws)? {
                ServerMsg::CommandList {
                    req_id: 1,
                    commands,
                } => {
                    if !commands.iter().any(|c| {
                        c.name == "rust-test"
                            && c.key.as_deref() == Some("C-c C-t")
                            && c.mode.as_deref() == Some("rust")
                    }) {
                        return Err(format!("missing rust-test command: {commands:?}"));
                    }
                    break;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("expected CommandList, got {other:?}")),
            }
        }

        // 3b. ListCommands with query="magit" surfaces Scheme-registered commands (`magit`, `magit-status`), exact match first.
        send_msg(
            &mut ws,
            &ClientMsg::ListCommands {
                req_id: 11,
                buf_id: Some(code_buf_id),
                query: Some("magit".into()),
            },
        );
        loop {
            match read_msg(&mut ws)? {
                ServerMsg::CommandList {
                    req_id: 11,
                    commands,
                } => {
                    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
                    if names.first() != Some(&"magit") || !names.contains(&"magit-status") {
                        return Err(format!(
                            "expected magit & magit-status in CommandList, got: {names:?}"
                        ));
                    }
                    break;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("expected CommandList, got {other:?}")),
            }
        }

        // 4. ListDirectory returns `src` dir then `README.md`, excluding `.env`.
        send_msg(
            &mut ws,
            &ClientMsg::ListDirectory {
                req_id: 2,
                path: None,
            },
        );
        loop {
            match read_msg(&mut ws)? {
                ServerMsg::DirectoryListing {
                    req_id: 2, entries, ..
                } => {
                    if entries.len() != 2
                        || entries[0].name != "src"
                        || !entries[0].is_dir
                        || entries[1].name != "README.md"
                    {
                        return Err(format!("unexpected directory listing: {entries:?}"));
                    }
                    break;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("expected DirectoryListing, got {other:?}")),
            }
        }

        // 5. TextEdit -> Undo -> Redo on GUI host.
        send_msg(
            &mut ws,
            &ClientMsg::TextEdit {
                buf_id: code_buf_id,
                base_rev: 0,
                client_op_id: 10,
                edits: vec![ByteEdit::new(0, 0, "// duo\n")],
            },
        );
        // Drain TextDelta + SyntaxHighlights for edit.
        let mut got_edit_delta = false;
        let mut got_edit_hl = false;
        while !(got_edit_delta && got_edit_hl) {
            match read_msg(&mut ws)? {
                ServerMsg::TextDelta { buf_id, .. } if buf_id == code_buf_id => {
                    got_edit_delta = true;
                }
                ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                    got_edit_hl = true;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected edit msg: {other:?}")),
            }
        }

        send_msg(
            &mut ws,
            &ClientMsg::TextUndo {
                buf_id: code_buf_id,
                redo: false,
            },
        );
        let mut got_undo_delta = false;
        let mut got_undo_hl = false;
        while !(got_undo_delta && got_undo_hl) {
            match read_msg(&mut ws)? {
                ServerMsg::TextDelta { buf_id, .. } if buf_id == code_buf_id => {
                    got_undo_delta = true;
                }
                ServerMsg::SyntaxHighlights { buf_id, .. } if buf_id == code_buf_id => {
                    got_undo_hl = true;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected undo msg: {other:?}")),
            }
        }

        send_msg(
            &mut ws,
            &ClientMsg::TextUndo {
                buf_id: code_buf_id,
                redo: true,
            },
        );
        let mut got_redo_delta = false;
        let mut got_redo_hl = false;
        while !(got_redo_delta && got_redo_hl) {
            match read_msg(&mut ws)? {
                ServerMsg::TextDelta { edits, .. }
                    if edits.iter().any(|e| e.text == "// duo\n") =>
                {
                    got_redo_delta = true;
                }
                ServerMsg::SyntaxHighlights { spans, .. }
                    if spans.iter().any(|s| s.face == "comment") =>
                {
                    got_redo_hl = true;
                }
                ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected redo msg: {other:?}")),
            }
        }

        // 6. Resize terminal to phone width, then Suspend -> host should restore 120x40.
        send_msg(
            &mut ws,
            &ClientMsg::TermResize {
                buf_id: term_buf_id,
                cols: 46,
                rows: 22,
            },
        );
        send_msg(&mut ws, &ClientMsg::Ping { seq: 100 });
        loop {
            if matches!(read_msg(&mut ws)?, ServerMsg::Pong { seq: 100 }) {
                break;
            }
        }
        send_msg(&mut ws, &ClientMsg::Suspend);
        send_msg(&mut ws, &ClientMsg::Ping { seq: 101 });
        loop {
            if matches!(read_msg(&mut ws)?, ServerMsg::Pong { seq: 101 }) {
                break;
            }
        }
        let _ = phase1_tx.send(Ok(()));
        phase2_rx.recv().map_err(|e| e.to_string())?;

        // 7. Resume -> receives fresh TextSnapshot + TermSnapshot, then receives TermNotification!
        send_msg(&mut ws, &ClientMsg::Resume);
        let mut resumed_text = false;
        let mut resumed_term = false;
        while !(resumed_text && resumed_term) {
            match read_msg(&mut ws)? {
                ServerMsg::TextSnapshot { buf_id, .. } if buf_id == code_buf_id => {
                    resumed_text = true;
                }
                ServerMsg::TermSnapshot { buf_id, .. } if buf_id == term_buf_id => {
                    resumed_term = true;
                }
                ServerMsg::SyntaxHighlights { .. }
                | ServerMsg::TermOutput { .. }
                | ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected resume msg: {other:?}")),
            }
        }
        let _ = phase3_tx.send(Ok(()));
        phase4_rx.recv().map_err(|e| e.to_string())?;

        // Wait for actionable TermNotification (explicit OSC 99 desktop notification).
        loop {
            match read_msg(&mut ws)? {
                ServerMsg::TermNotification {
                    buf_id,
                    title,
                    body,
                    kind: Some(WireTermNotificationKind::Desktop),
                    notif_id,
                    ..
                } if buf_id == term_buf_id
                    && title == "Claude"
                    && body == "Build ready"
                    && notif_id.as_deref() == Some("n-1") =>
                {
                    break;
                }
                ServerMsg::TermNotification {
                    buf_id, bell: true, ..
                } if buf_id == term_buf_id => {
                    return Err("plain shell Bell must not emit TermNotification".into());
                }
                ServerMsg::BufferUpdated { .. }
                | ServerMsg::TermOutput { .. }
                | ServerMsg::TermNotification { .. } => {}
                other => return Err(format!("unexpected notif msg: {other:?}")),
            }
        }

        let _ = ws.close();
        Ok(())
    });

    // Pump GPUI until phase 1 (Suspend verified).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        match phase1_rx.try_recv() {
            Ok(Ok(())) => break,
            Ok(Err(e)) => panic!("phase 1 failed: {e}"),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(std::time::Instant::now() < deadline, "timed out in phase 1");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("ws_thread died early: {:?}", ws_thread.join().unwrap());
            }
        }
    }

    // Verify Suspend released terminal resize back to desktop 120x40 and redo text stuck!
    host.read_with(cx, |e, _| {
        assert_eq!(
            e.terminals[&tid].size(),
            crate::terminal::TermSize {
                columns: 120,
                screen_lines: 40,
            }
        );
        let doc = e.doc_by_id(code_buf_id).unwrap();
        assert_eq!(doc.buffer.full_text(), "// duo\nfn main() {}\n");
    });
    let _ = phase2_tx.send(());

    // Pump GPUI until phase 3 (Resume snapshots received).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        match phase3_rx.try_recv() {
            Ok(Ok(())) => break,
            Ok(Err(e)) => panic!("phase 3 failed: {e}"),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(std::time::Instant::now() < deadline, "timed out in phase 3");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("ws_thread died early: {:?}", ws_thread.join().unwrap());
            }
        }
    }

    // Emit a stray plain-shell Bell (must be filtered out) followed by an
    // explicit OSC 99 desktop notification (must arrive as TermNotification).
    let _ = phase4_tx.send(());
    host.update(cx, |e, cx| {
        e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                id: "n-1".into(),
                title: "Claude".into(),
                body: "Build ready".into(),
                ..Default::default()
            }),
            cx,
        );
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ws_thread.is_finished() {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for TermNotification"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    ws_thread.join().unwrap().unwrap();

    host.update(cx, |e, cx| e.stop_multiplexer_host("test done", cx));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[gpui::test]
fn multiplexer_term_notifications_filter_noise_and_dedupe_for_ios(cx: &mut gpui::TestAppContext) {
    test_context(cx);
    let ed = cx.new(Editor::new);
    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let (tid, ios_outbox) = ed.update(cx, |e, cx| {
        e.make_terminal(
            crate::script::MakeTerminalArgs {
                id: 903,
                name: String::new(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "sleep 30".into()],
                directory: "/tmp".into(),
                env: Default::default(),
            },
            cx,
        );
        let tid = e
            .active_terminal_id()
            .expect("expected local terminal to open");
        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "t-owner".into(),
                level: AccessLevel::Owner,
            },
            "test-host".into(),
            cx,
        );
        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        let (_ios_id, outbox) = e
            .multiplexer_host
            .as_ref()
            .unwrap()
            .hub
            .register_client_with_token(
                "ios-test".into(),
                "ios-test".into(),
                owner,
                None,
                crate::multiplexer::server::ClientCaps {
                    allow_term_notifications: true,
                    ..Default::default()
                },
            )
            .unwrap();
        (tid, outbox)
    });
    let drain_notifs = || -> Vec<ServerMsg> {
        ios_outbox
            .drain_batch()
            .0
            .into_iter()
            .filter(|m| matches!(m, ServerMsg::TermNotification { .. }))
            .collect()
    };

    // 1. Short shell command start + finish + stray plain-shell BEL -> ZERO TermNotifications.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(tid, crate::terminal::TermEvent::Command("ls".into()), cx);
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Prompt(rustty::PromptMark::CommandExecuted),
            cx,
        );
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Prompt(rustty::PromptMark::CommandFinished {
                exit_code: Some(0),
            }),
            cx,
        );
        e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
    });
    assert!(
        drain_notifs().is_empty(),
        "command start, short ls, and plain shell bell must not send TermNotification"
    );

    // 2. Switch to AI agent: running BEL sends EXACTLY ONE AgentFinished notification
    //    (not double-fired as Bell + AgentFinished), and oscillating again is deduped.
    ed.update(cx, |e, cx| {
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Command("claude".into()),
            cx,
        );
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Title("✳ Claude Code".into()),
            cx,
        );
        let _ = ios_outbox.drain_batch();
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Title("⠋ Working".into()),
            cx,
        );
        e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
        // Oscillate again without user input -> deduped on wire!
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Progress(rustty::ProgressState::Indeterminate),
            cx,
        );
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Progress(rustty::ProgressState::Hidden),
            cx,
        );
    });
    let agent_notifs = drain_notifs();
    assert_eq!(
        agent_notifs.len(),
        1,
        "running agent BEL + oscillation must emit exactly one TermNotification: {agent_notifs:?}"
    );
    assert!(matches!(
        agent_notifs[0],
        ServerMsg::TermNotification {
            bell: true,
            command_running: false,
            kind: Some(WireTermNotificationKind::AgentFinished),
            ..
        }
    ));

    // 3. Remote input resets the wire latch so the next turn notifies iOS again,
    //    and OSC 99 Low urgency is ignored while Normal/Critical carry structured metadata.
    ed.update(cx, |e, cx| {
        e.terminal_input_remote(tid, b"next\r".to_vec(), cx);
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                id: "low-1".into(),
                title: "Claude".into(),
                body: "Background".into(),
                urgency: rustty::NotificationUrgency::Low,
                ..Default::default()
            }),
            cx,
        );
        e.on_terminal_event(
            tid,
            crate::terminal::TermEvent::Notification(rustty::DesktopNotification {
                id: "turn-2".into(),
                title: "Claude".into(),
                body: "Ready".into(),
                urgency: rustty::NotificationUrgency::Normal,
                ..Default::default()
            }),
            cx,
        );
        // Once OSC 99 has been used, subsequent BELs must not emit duplicate wire notifications.
        e.terminal_input_remote(tid, b"more\r".to_vec(), cx);
        e.on_terminal_event(tid, crate::terminal::TermEvent::Bell, cx);
    });
    let osc_notifs = drain_notifs();
    assert_eq!(
        osc_notifs.len(),
        1,
        "expected only the Normal OSC 99 notification (no Low, no post-OSC99 BEL): {osc_notifs:?}"
    );
    assert!(matches!(
        &osc_notifs[0],
        ServerMsg::TermNotification {
            title,
            body,
            kind: Some(WireTermNotificationKind::Desktop),
            notif_id,
            urgency: Some(1),
            ..
        } if title == "Claude" && body == "Ready" && notif_id.as_deref() == Some("turn-2")
    ));

    ed.update(cx, |e, cx| {
        e.on_terminal_event(tid, crate::terminal::TermEvent::Exit, cx);
        e.stop_multiplexer_host("test done", cx);
    });
}
