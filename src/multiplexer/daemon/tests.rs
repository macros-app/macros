use super::*;
use crate::multiplexer::client::{fetch_buffer_list, pair_exchange};
use crate::multiplexer::config::parse_pair_uri;

#[test]
fn headless_daemon_serves_text_and_hex_without_gui() {
    let tmp = std::env::temp_dir().join(format!(
        "macros-daemon-test-{}",
        crate::multiplexer::random_hex(6).unwrap()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("hello.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    let bin_file = tmp.join("blob.bin");
    std::fs::write(&bin_file, [0x00u8, 0xDE, 0xAD, 0xBE, 0xEF]).unwrap();

    let mut core = SessionCore::new("headless-box".into(), tmp.to_string_lossy().into());
    let txt_id = core.open_file(&file).unwrap();
    let hex_id = core.open_file(&bin_file).unwrap();
    assert_eq!(core.docs[&txt_id].kind, BufferKind::Text);
    assert_eq!(core.docs[&hex_id].kind, BufferKind::Hex);

    let tr = Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
    let hub = Arc::new(MultiplexerHub::new());
    let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
        core: Arc::new(Mutex::new(core)),
        hub: hub.clone(),
    });
    let server = MultiplexerServer::start(
        tr,
        AuthPolicy::Token {
            token: "daemon-secret".into(),
            level: AccessLevel::Owner,
        },
        backend,
        hub,
    );

    let pairing = server.create_pairing(AccessLevel::Owner).unwrap();
    let parsed = parse_pair_uri(&pairing.uri).unwrap();
    let exchanged = pair_exchange(&parsed, "cli-test").unwrap();
    assert!(exchanged.token.as_deref().is_some_and(|t| !t.is_empty()));

    let buffers = fetch_buffer_list(
        &exchanged.base_url,
        exchanged.token.as_deref(),
        exchanged.cert_fingerprint.as_deref(),
    )
    .unwrap();
    assert!(
        buffers
            .iter()
            .any(|b| b.name == "hello.rs" && b.kind == BufferKind::Text)
    );
    assert!(
        buffers
            .iter()
            .any(|b| b.name == "blob.bin" && b.kind == BufferKind::Hex)
    );

    server.stop("test complete");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn headless_daemon_supports_grid_formulas_hex_edit_and_terminals() {
    let tmp = std::env::temp_dir().join(format!(
        "macros-daemon-rich-{}",
        crate::multiplexer::random_hex(6).unwrap()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let txt_file = tmp.join("notes.txt");
    std::fs::write(&txt_file, "hello world\n").unwrap();
    let csv_file = tmp.join("budget.csv");
    std::fs::write(&csv_file, "Item,Amount\nCoffee,5\nTea,7\n").unwrap();
    let bin_file = tmp.join("patch.bin");
    std::fs::write(&bin_file, [0x00u8, 0x01, 0x02]).unwrap();

    let mut core = SessionCore::new("rich-box".into(), tmp.to_string_lossy().into());
    core.resize_policy = TerminalResizePolicy::Smallest;
    let txt_id = core.open_file(&txt_file).unwrap();
    let csv_id = core.open_file(&csv_file).unwrap();
    let hex_id = core.open_file(&bin_file).unwrap();
    assert_eq!(core.docs[&txt_id].kind, BufferKind::Text);
    assert_eq!(core.docs[&csv_id].kind, BufferKind::Grid);
    assert_eq!(core.docs[&hex_id].kind, BufferKind::Hex);

    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    let backend = HeadlessMultiplexerBackend {
        core: core_arc.clone(),
        hub: hub.clone(),
    };
    let owner = PeerPermissions::for_level(AccessLevel::Owner);

    // 0. TextEdit works on Text buffers (regression test for wrong BufferKind::Hex check).
    let text_msgs = backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::TextEdit {
            buf_id: txt_id,
            base_rev: 0,
            client_op_id: 99,
            edits: vec![crate::multiplexer::protocol::ByteEdit::new(0, 5, "HELLO")],
        },
    );
    assert!(matches!(
        text_msgs[0],
        ServerMsg::TextDelta {
            ack_client_op: Some(99),
            ..
        }
    ));
    assert_eq!(
        core_arc.lock().unwrap().docs[&txt_id].buffer.full_text(),
        "HELLO world\n"
    );

    // 1. Grid subscribe + formula SetCell + live recalculation.
    let snap_msgs = backend.subscribe(1, csv_id, None, None).unwrap();
    assert!(matches!(snap_msgs[0], ServerMsg::GridSnapshot { .. }));
    let delta_msgs = backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::GridOp {
            buf_id: csv_id,
            base_rev: 0,
            client_op_id: 1,
            op: GridMutation::SetCell {
                sheet: 0,
                row: 3,
                col: 1,
                input: "=SUM(B2:B3)".into(),
            },
        },
    );
    match &delta_msgs[0] {
        ServerMsg::GridDelta { delta, .. } => {
            let sum_cell = delta
                .cells
                .iter()
                .find(|c| c.row == 3 && c.col == 1)
                .expect("formula cell returned");
            assert_eq!(sum_cell.display, "12");
            assert_eq!(sum_cell.raw.as_deref(), Some("=SUM(B2:B3)"));
        }
        other => panic!("expected GridDelta, got {other:?}"),
    }

    // 2. HexEdit works (regression test for the prior BufferKind::Text check bug).
    let hex_msgs = backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::HexEdit {
            buf_id: hex_id,
            base_rev: 0,
            client_op_id: 2,
            op: crate::multiplexer::protocol::HexMutation::Overwrite {
                offset: 1,
                bytes_b64: B64.encode([0xFFu8]),
            },
        },
    );
    assert!(matches!(
        hex_msgs[0],
        ServerMsg::HexDelta { new_len: 3, .. }
    ));
    assert_eq!(
        core_arc.lock().unwrap().docs[&hex_id].hex_bytes.as_deref(),
        Some(&[0x00u8, 0xFF, 0x02][..])
    );

    // 3. Headless rustty terminal spawns, runs a command, and returns TermSnapshot.
    #[cfg(unix)]
    {
        let cmd = rustty::ShellCommand::shell_script(
            "printf 'HEADLESS_TERM_OK\\r\\n'",
            Some("/bin/sh".into()),
            None,
            Default::default(),
        );
        let term_id =
            SessionCore::spawn_terminal(&core_arc, &hub, "*terminal*".into(), Some(cmd), 80, 24)
                .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_text = false;
        while std::time::Instant::now() < deadline {
            let msgs = backend.subscribe(1, term_id, None, None).unwrap();
            if let ServerMsg::TermSnapshot { snapshot, .. } = &msgs[0] {
                let combined: String = snapshot
                    .lines
                    .iter()
                    .flat_map(|r| r.runs.iter().map(|run| run.text.as_str()))
                    .collect();
                if combined.contains("HEADLESS_TERM_OK") {
                    saw_text = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_text, "headless terminal did not stream output");

        // TermResize and Smallest-policy disconnect must NOT deadlock `self.core`.
        let _ = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 100,
                rows: 30,
            },
        );
        let _ = backend.handle_client_msg(
            2,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 70,
                rows: 20,
            },
        );
        backend.on_client_disconnected(2);
        let msgs = backend.subscribe(1, term_id, None, None).unwrap();
        assert!(matches!(
            msgs[0],
            ServerMsg::TermSnapshot {
                snapshot: WireTermSnapshot {
                    cols: 100,
                    rows: 30,
                    ..
                },
                ..
            }
        ));

        // TermPaste enforces read-only permissions and forwards bracketed-paste-aware text.
        let ro = PeerPermissions::for_level(AccessLevel::ReadOnly);
        let ro_paste = backend.handle_client_msg(
            3,
            &ro,
            ClientMsg::TermPaste {
                buf_id: term_id,
                text: "/tmp/file.png".into(),
            },
        );
        assert!(matches!(
            ro_paste.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ));

        let ok_paste = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TermPaste {
                buf_id: term_id,
                text: "/tmp/file.png".into(),
            },
        );
        assert!(ok_paste.is_empty());

        // TermScroll & TermSearch work read-only over the headless terminal.
        let scroll_reply = backend.handle_client_msg(
            3,
            &ro,
            ClientMsg::TermScroll {
                buf_id: term_id,
                req_id: 11,
                display_offset: 0,
            },
        );
        assert!(matches!(
            scroll_reply.as_slice(),
            [ServerMsg::TermScrollbackPage { req_id: 11, .. }]
        ));

        let search_reply = backend.handle_client_msg(
            3,
            &ro,
            ClientMsg::TermSearch {
                buf_id: term_id,
                req_id: 12,
                query: "HEADLESS_TERM_OK".into(),
                case_sensitive: true,
            },
        );
        assert!(matches!(
            search_reply.as_slice(),
            [ServerMsg::TermSearchResults {
                req_id: 12,
                matches,
                ..
            }] if !matches.is_empty()
        ));

        // TermMouse, TermFocus, and SpawnTerminal enforce can_edit.
        assert!(matches!(
            backend
                .handle_client_msg(
                    3,
                    &ro,
                    ClientMsg::TermMouse {
                        buf_id: term_id,
                        button: 0,
                        kind: 0,
                        col: 1,
                        row: 1,
                        modifiers: 0,
                    },
                )
                .as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ));
        assert!(matches!(
            backend
                .handle_client_msg(
                    3,
                    &ro,
                    ClientMsg::SpawnTerminal {
                        name: None,
                        directory: None,
                    },
                )
                .as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ));
        assert!(
            backend
                .handle_client_msg(
                    1,
                    &owner,
                    ClientMsg::TermFocus {
                        buf_id: term_id,
                        focused: true,
                    },
                )
                .is_empty()
        );

        // OpenMagit on the headless daemon returns a clear InvalidRequest error.
        assert!(matches!(
            backend
                .handle_client_msg(
                    1,
                    &owner,
                    ClientMsg::OpenMagit {
                        directory: Some(tmp.to_string_lossy().into_owned()),
                    },
                )
                .as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                ..
            }]
        ));
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn daemon_writer_upload_buffer_image_and_save_buffer_as() {
    let tmp = std::env::temp_dir().join(format!("macros-daemon-prose-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let post = tmp.join("post.md");
    std::fs::write(&post, "# Post\n").unwrap();

    let mut core = SessionCore::new("daemon".into(), tmp.to_string_lossy().into_owned());
    core.uploads_dir_override = Some(tmp.join("uploads"));
    let saved_id = core.insert_loaded_file(post.clone(), b"# Post\n".to_vec());
    core.docs.get_mut(&saved_id).unwrap().major_mode = "prose-mode".into();

    let unsaved_id =
        core.add_text_buffer("untitled.md".into(), None, "# Draft\n".into(), "prose-mode");
    let initial_rev = core.docs[&unsaved_id].rev_log.current_rev();

    let backend = HeadlessMultiplexerBackend {
        core: Arc::new(Mutex::new(core)),
        hub: Arc::new(MultiplexerHub::new()),
    };

    assert!(backend.capabilities().iter().any(|c| c == "prose_images"));

    // 1. Saved prose buffer places image in `<doc_dir>/assets/pic.png`.
    let png_bytes = b"\x89PNG\r\n\x1a\nFAKE-PNG-BYTES";
    let resp = backend
        .upload_buffer_image(saved_id, "pic.png", png_bytes)
        .unwrap();
    assert_eq!(resp.markdown_src.as_deref(), Some("assets/pic.png"));
    assert!(!resp.staged);
    assert!(tmp.join("assets/pic.png").exists());
    assert_eq!(
        backend.read_blob(&resp.sha256).as_deref(),
        Some(&png_bytes[..])
    );

    // Unsupported file extension is rejected.
    assert!(
        backend
            .upload_buffer_image(saved_id, "bad.rs", b"fn x(){}")
            .is_err()
    );

    // 2. Unsaved prose buffer stages image, then SaveBufferAs relocates it beside the new file.
    let staged_resp = backend
        .upload_buffer_image(unsaved_id, "hero.png", png_bytes)
        .unwrap();
    assert!(staged_resp.staged);
    let staged_src = staged_resp.markdown_src.clone().unwrap();

    let owner = PeerPermissions::for_level(AccessLevel::Owner);
    let edit_reply = backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::TextEdit {
            buf_id: unsaved_id,
            base_rev: initial_rev,
            client_op_id: 1,
            edits: vec![crate::multiplexer::protocol::ByteEdit::new(
                8,
                8,
                format!("\n![Hero](<{staged_src}>)\n"),
            )],
        },
    );
    assert!(
        edit_reply
            .iter()
            .any(|m| matches!(m, ServerMsg::DecorationsDelta { decorations, .. } if decorations.prose_images.contains_key(&staged_src))),
        "expected DecorationsDelta with staged prose image (staged_src={staged_src:?}), got: {edit_reply:?}"
    );

    let dest_dir = tmp.join("published");
    std::fs::create_dir_all(&dest_dir).unwrap();
    let dest_file = dest_dir.join("story.md");
    let save_reply = backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::SaveBufferAs {
            buf_id: unsaved_id,
            path: dest_file.to_string_lossy().into_owned(),
        },
    );
    assert!(
        save_reply.is_empty(),
        "expected clean save-as: {save_reply:?}"
    );

    let saved_text = std::fs::read_to_string(&dest_file).unwrap();
    assert!(
        saved_text.contains("![Hero](assets/hero.png)"),
        "expected relocated relative path, got:\n{saved_text}"
    );
    assert!(dest_dir.join("assets/hero.png").exists());

    // Subscribing now returns prose_images mapped to assets/hero.png.
    let snap = backend.subscribe(2, unsaved_id, None, None).unwrap();
    assert!(
        snap.iter().any(|m| matches!(
            m,
            ServerMsg::TextSnapshot { decorations, .. }
                if decorations.prose_images.get("assets/hero.png") == Some(&staged_resp.sha256)
        )),
        "expected TextSnapshot with prose_images for assets/hero.png"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn headless_daemon_streams_opt_in_syntax_highlights_only_to_capable_clients() {
    let mut core = SessionCore::new("hl-box".into(), "/tmp".into());
    let rs_id = core.add_text_buffer(
        "main.rs".into(),
        Some(PathBuf::from("/tmp/main.rs")),
        "fn main() {\n    let s = \"hello\";\n}\n".into(),
        "rust-mode",
    );
    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    let owner = PeerPermissions::for_level(AccessLevel::Owner);

    let (ios_id, ios_outbox) = hub
        .register_client_with_token(
            "ios".into(),
            "ios".into(),
            owner.clone(),
            None,
            crate::multiplexer::server::ClientCaps {
                allow_syntax_highlights: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (desktop_id, desktop_outbox) = hub
        .register_client_with_token(
            "desktop".into(),
            "desktop".into(),
            owner.clone(),
            None,
            crate::multiplexer::server::ClientCaps::default(),
        )
        .unwrap();
    hub.set_subscribed(ios_id, rs_id, true);
    hub.set_subscribed(desktop_id, rs_id, true);

    let backend = HeadlessMultiplexerBackend {
        core: core_arc.clone(),
        hub: hub.clone(),
    };

    // 1. Subscribing as iOS returns TextSnapshot + SyntaxHighlights with Rust tokens.
    let ios_sub = backend.subscribe(ios_id, rs_id, None, None).unwrap();
    assert_eq!(ios_sub.len(), 2);
    assert!(matches!(ios_sub[0], ServerMsg::TextSnapshot { .. }));
    match &ios_sub[1] {
        ServerMsg::SyntaxHighlights {
            buf_id,
            rev,
            spans,
            language,
            ..
        } => {
            assert_eq!(*buf_id, rs_id);
            assert_eq!(*rev, 0);
            assert_eq!(language.as_deref(), Some("rust"));
            assert!(spans.iter().any(|s| s.face == "keyword"));
            assert!(spans.iter().any(|s| s.face == "string"));
        }
        other => panic!("expected SyntaxHighlights, got {other:?}"),
    }

    // 2. Subscribing as desktop client returns ONLY TextSnapshot.
    let desktop_sub = backend.subscribe(desktop_id, rs_id, None, None).unwrap();
    assert_eq!(desktop_sub.len(), 1);
    assert!(matches!(desktop_sub[0], ServerMsg::TextSnapshot { .. }));

    // 3. Editing from desktop broadcasts TextDelta + SyntaxHighlights to iOS,
    //    and returns ONLY TextDelta to desktop.
    let edit_reply = backend.handle_client_msg(
        desktop_id,
        &owner,
        ClientMsg::TextEdit {
            buf_id: rs_id,
            base_rev: 0,
            client_op_id: 1,
            edits: vec![crate::multiplexer::protocol::ByteEdit::new(
                0,
                0,
                "// comment\n",
            )],
        },
    );
    assert_eq!(edit_reply.len(), 1);
    assert!(matches!(edit_reply[0], ServerMsg::TextDelta { rev: 1, .. }));

    let (ios_msgs, _, _) = ios_outbox.drain_batch();
    assert_eq!(ios_msgs.len(), 2);
    assert!(matches!(ios_msgs[0], ServerMsg::TextDelta { rev: 1, .. }));
    match &ios_msgs[1] {
        ServerMsg::SyntaxHighlights { rev: 1, spans, .. } => {
            assert!(spans.iter().any(|s| s.face == "comment"));
        }
        other => panic!("expected SyntaxHighlights at rev 1, got {other:?}"),
    }
    let (desktop_msgs, _, _) = desktop_outbox.drain_batch();
    assert!(desktop_msgs.is_empty());

    // 4. On-demand RequestHighlights returns only spans within requested byte range.
    let range_reply = backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::RequestHighlights {
            buf_id: rs_id,
            start_byte: 0,
            end_byte: 11,
        },
    );
    assert_eq!(range_reply.len(), 1);
    match &range_reply[0] {
        ServerMsg::SyntaxHighlights {
            range_start,
            range_end,
            spans,
            ..
        } => {
            assert_eq!((*range_start, *range_end), (0, 11));
            assert!(spans.iter().all(|s| s.end <= 11));
            assert!(spans.iter().any(|s| s.face == "comment"));
        }
        other => panic!("expected SyntaxHighlights for range, got {other:?}"),
    }
}

#[test]
fn headless_daemon_active_terminal_resize_handoff_on_interaction_and_unsubscribe() {
    let mut core = SessionCore::new("term-box".into(), "/tmp".into());
    core.resize_policy = TerminalResizePolicy::Active;
    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    let term_id =
        SessionCore::spawn_terminal(&core_arc, &hub, "*term*".into(), None, 80, 24).unwrap();
    let backend = HeadlessMultiplexerBackend {
        core: core_arc.clone(),
        hub: hub.clone(),
    };
    let owner = PeerPermissions::for_level(AccessLevel::Owner);

    let term_dims = || {
        let core = core_arc.lock().unwrap();
        let snap = core.docs[&term_id]
            .terminal
            .as_ref()
            .unwrap()
            .session
            .snapshot();
        (snap.cols, snap.rows)
    };

    // Client 1 sets 100x30, then client 2 (phone) sets 48x22.
    backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::TermResize {
            buf_id: term_id,
            cols: 100,
            rows: 30,
        },
    );
    assert_eq!(term_dims(), (100, 30));

    backend.handle_client_msg(
        2,
        &owner,
        ClientMsg::TermResize {
            buf_id: term_id,
            cols: 48,
            rows: 22,
        },
    );
    assert_eq!(term_dims(), (48, 22));

    // Client 1 gains focus -> PTY hands back to 100x30.
    backend.handle_client_msg(
        1,
        &owner,
        ClientMsg::TermFocus {
            buf_id: term_id,
            focused: true,
        },
    );
    assert_eq!(term_dims(), (100, 30));

    // Client 1 unsubscribes -> PTY hands back to client 2's 48x22.
    backend.on_client_unsubscribed(1, term_id);
    assert_eq!(term_dims(), (48, 22));
}

#[test]
fn headless_daemon_supports_redo_directory_listing_and_suspend_resize_release() {
    let tmp = std::env::temp_dir().join(format!(
        "macros-daemon-mobile-{}",
        crate::multiplexer::random_hex(6).unwrap()
    ));
    std::fs::create_dir_all(tmp.join("subdir")).unwrap();
    std::fs::write(tmp.join("alpha.rs"), "fn a() {}\n").unwrap();
    std::fs::write(tmp.join(".env"), "SECRET=123\n").unwrap();
    std::fs::write(tmp.join("id_rsa"), "PRIVATE\n").unwrap();

    let mut core = SessionCore::new("mobile-box".into(), tmp.to_string_lossy().into());
    let rs_id = core.add_text_buffer(
        "alpha.rs".into(),
        Some(tmp.join("alpha.rs")),
        "fn a() {}\n".into(),
        "rust-mode",
    );
    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    let term_id =
        SessionCore::spawn_terminal(&core_arc, &hub, "*term*".into(), None, 80, 24).unwrap();
    let owner = PeerPermissions::for_level(AccessLevel::Owner);
    let (ios_id, _) = hub
        .register_client_with_token(
            "ios".into(),
            "ios".into(),
            owner.clone(),
            None,
            crate::multiplexer::server::ClientCaps {
                allow_syntax_highlights: true,
                ..Default::default()
            },
        )
        .unwrap();
    hub.set_subscribed(ios_id, rs_id, true);

    let backend = HeadlessMultiplexerBackend {
        core: core_arc.clone(),
        hub: hub.clone(),
    };

    // 1. Edit -> Undo -> Redo round-trip (with updated highlights).
    let _ = backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::TextEdit {
            buf_id: rs_id,
            base_rev: 0,
            client_op_id: 1,
            edits: vec![crate::multiplexer::protocol::ByteEdit::new(0, 0, "// hi\n")],
        },
    );
    assert!(
        core_arc.lock().unwrap().docs[&rs_id]
            .buffer
            .full_text()
            .starts_with("// hi\n")
    );

    let undo_reply = backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::TextUndo {
            buf_id: rs_id,
            redo: false,
        },
    );
    assert!(matches!(undo_reply[0], ServerMsg::TextDelta { .. }));
    assert_eq!(
        core_arc.lock().unwrap().docs[&rs_id].buffer.full_text(),
        "fn a() {}\n"
    );

    let redo_reply = backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::TextUndo {
            buf_id: rs_id,
            redo: true,
        },
    );
    assert!(matches!(redo_reply[0], ServerMsg::TextDelta { .. }));
    assert!(redo_reply.iter().any(|m| matches!(
        m,
        ServerMsg::SyntaxHighlights { spans, .. } if spans.iter().any(|s| s.face == "comment")
    )));
    assert_eq!(
        core_arc.lock().unwrap().docs[&rs_id].buffer.full_text(),
        "// hi\nfn a() {}\n"
    );

    // 2. ListDirectory sorts dirs first and hides sensitive excluded files.
    let dir_reply = backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::ListDirectory {
            req_id: 55,
            path: None,
        },
    );
    match &dir_reply[0] {
        ServerMsg::DirectoryListing {
            req_id: 55,
            entries,
            ..
        } => {
            assert_eq!(
                entries.len(),
                2,
                "expected subdir + alpha.rs only: {entries:?}"
            );
            assert_eq!(entries[0].name, "subdir");
            assert!(entries[0].is_dir);
            assert_eq!(entries[1].name, "alpha.rs");
            assert!(!entries[1].is_dir);
            assert!(entries[1].size > 0);
        }
        other => panic!("expected DirectoryListing, got {other:?}"),
    }

    // 3. Suspending active terminal client hands PTY size back to other client.
    backend.handle_client_msg(
        10,
        &owner,
        ClientMsg::TermResize {
            buf_id: term_id,
            cols: 100,
            rows: 30,
        },
    );
    backend.handle_client_msg(
        ios_id,
        &owner,
        ClientMsg::TermResize {
            buf_id: term_id,
            cols: 44,
            rows: 20,
        },
    );
    backend.on_client_suspended(ios_id);
    let snap = core_arc.lock().unwrap().docs[&term_id]
        .terminal
        .as_ref()
        .unwrap()
        .session
        .snapshot();
    assert_eq!((snap.cols, snap.rows), (100, 30));

    let _ = std::fs::remove_dir_all(&tmp);
}
