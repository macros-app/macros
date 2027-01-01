use super::*;
use crate::multiplexer::AccessLevel;
use crate::multiplexer::transport::AuthPolicy;
use crate::multiplexer::transport::local_https::LocalHttpsTransport;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[gpui::test]
fn two_editors_pair_sync_host_colon_name_buffers_and_edit_bidirectionally(
    cx: &mut gpui::TestAppContext,
) {
    test_context(cx);
    let host_ed = cx.new(Editor::new);
    let client_ed = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

    // Host opens notes.txt, sheet.csv, bin.dat, then focuses host.rs; creates pairing QR.
    let (pair_uri, qr_path) = host_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("notes.txt".into(), None, "hello"));
        let wb = sheets::grid::model::Workbook::from_cells(
            "Sheet1",
            vec![(0, 0, "42".into()), (1, 0, "58".into())],
        );
        let mut gdoc = make_document("sheet.csv".into(), None, "");
        gdoc.grid = Some(Box::new(grid::GridDoc::new(
            wb,
            Some("csv".into()),
            0,
            &e.grid_ui.opts,
        )));
        e.switch_to_doc(gdoc);
        let mut hdoc = make_document("bin.dat".into(), None, "");
        hdoc.hex = Some(Box::new(hexbuf::HexDoc::new(vec![1, 2, 3, 4])));
        e.switch_to_doc(hdoc);
        e.switch_to_doc(make_document("host.rs".into(), None, "fn main() {}"));

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "pair-only".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        let (pairing, qr) = e
            .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
            .unwrap();
        (pairing.uri, qr)
    });

    // Verify crisp PNG QR file was written.
    let qr_bytes = std::fs::read(&qr_path).unwrap();
    assert_eq!(&qr_bytes[..8], b"\x89PNG\r\n\x1a\n");

    // Client pairs & connects using the macros+pair:// URI.
    client_ed.update(cx, |e, cx| {
        e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
    });

    // Pump until client connects and receives host's BufferList.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = client_ed.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("workstation")
                .is_some_and(|c| c.connected && !c.remote_buffers.is_empty())
        });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client did not connect & receive BufferList"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Open remote text, grid, and hex buffers (`workstation:notes.txt`, etc.).
    client_ed.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("workstation", "sheet.csv", cx);
        e.multiplexer_open_remote_buffer("workstation", "bin.dat", cx);
        e.multiplexer_open_remote_buffer("workstation", "notes.txt", cx);
        assert_eq!(e.active.name, "workstation:notes.txt");
    });

    // Pump until all three snapshots arrive.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let synced = client_ed.read_with(cx, |e, _| {
            let text_ok = e.active.buffer.full_text() == "hello";
            let grid_ok = e
                .doc_by_name("workstation:sheet.csv")
                .and_then(|d| d.grid.as_ref())
                .is_some_and(|g| g.wb.cell(0, 0, 0) == "42");
            let hex_ok = e
                .doc_by_name("workstation:bin.dat")
                .and_then(|d| d.hex.as_ref())
                .is_some_and(|h| h.data.bytes() == [1, 2, 3, 4]);
            text_ok && grid_ok && hex_ok
        });
        if synced {
            break;
        }
        assert!(Instant::now() < deadline, "remote snapshots did not arrive");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client edits `workstation:notes.txt` locally -> propagates to inactive `notes.txt` on host!
    client_ed.update(cx, |e, _| {
        e.apply_tracked_replace(5..5, " world");
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_updated = host_ed.read_with(cx, |e, _| {
            e.active.name == "host.rs"
                && e.doc_by_name("notes.txt")
                    .is_some_and(|d| d.buffer.full_text() == "hello world")
        });
        if host_updated {
            break;
        }
        assert!(Instant::now() < deadline, "client edit did not reach host");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Clean shutdown.
    client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
    host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
}

#[gpui::test]
fn multiplexer_syncs_tab_groups_split_panes_and_new_tab_group_bidirectionally(
    cx: &mut gpui::TestAppContext,
) {
    test_context(cx);
    let host_ed = cx.new(Editor::new);
    let client_ed = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

    // Host has a SINGLE tab group with a horizontal split pane containing two buffers.
    let pair_uri = host_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document(
            "left.rs".into(),
            Some(PathBuf::from("/work/proj/left.rs")),
            "fn left() {}",
        ));
        let right_pane = e.next_pane_id;
        e.split_window(SplitAxis::Horizontal, cx);
        e.select_pane(right_pane, cx);
        e.switch_to_doc(make_document(
            "right.rs".into(),
            Some(PathBuf::from("/work/proj/right.rs")),
            &(0..80)
                .map(|i| format!("// line {i}\n"))
                .collect::<String>(),
        ));
        e.line_height = px(20.0);
        e.viewport_height = px(200.0);
        assert_eq!(e.workspace_tabs.len(), 1);
        assert_eq!(e.layout.leaves().len(), 2);

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "pair-only".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        let (pairing, _) = e
            .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
            .unwrap();
        pairing.uri
    });

    // Client also has a local buffer so we can verify switching back to Default preserves it.
    client_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("local.rs".into(), None, "local"));
        e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
    });

    // Pump until client connects and receives BufferList with the host's tab group.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = client_ed.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("workstation")
                .is_some_and(|c| c.connected && !c.remote_tab_groups.is_empty())
        });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client did not receive host tab_groups"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Switching to the remote host honors the server's single tab group + split pane!
    client_ed.update(cx, |e, cx| {
        e.buffer_switcher_select_host(Some("workstation"), cx);
        assert_eq!(
            e.layout.leaves().len(),
            2,
            "client should mirror server's 2-pane split"
        );
        let pane_bufs: Vec<String> = e.panes.iter().map(|p| p.buffer.clone()).collect();
        assert!(pane_bufs.contains(&"workstation:left.rs".to_string()));
        assert!(pane_bufs.contains(&"workstation:right.rs".to_string()));

        let tabs = e.titlebar_tabs();
        assert_eq!(
            tabs.len(),
            1,
            "client should show 1 tab group instead of 1 tab per buffer: {tabs:?}"
        );
        assert_eq!(tabs[0].label.as_ref(), "proj");
        assert_eq!(tabs[0].icons.len(), 2);
        assert_eq!(tabs[0].buffers.len(), 2);
        assert!(matches!(
            &tabs[0].target,
            TitlebarTabTarget::RemoteTabGroup { alias, .. } if alias == "workstation"
        ));
    });

    // Wait for both remote buffer snapshots to populate.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let synced = client_ed.read_with(cx, |e, _| {
            e.doc_by_name("workstation:left.rs")
                .is_some_and(|d| d.buffer.full_text() == "fn left() {}")
                && e.doc_by_name("workstation:right.rs")
                    .is_some_and(|d| d.buffer.full_text().starts_with("// line 0\n"))
        });
        if synced {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "split buffer snapshots did not arrive"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Scrolling on the client updates the server's scroll position proportionally by line!
    client_ed.update(cx, |e, _| {
        assert_eq!(e.active.name, "workstation:right.rs");
        e.line_height = px(16.0);
        e.viewport_height = px(160.0);
        e.active.scroll_offset = px(240.0); // 15 lines at 16px/line
        e.multiplexer_client_sync_active_scroll();
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_scroll = host_ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));
        // Host line_height = 20px -> 15 lines = 300px.
        if (host_scroll - 300.0).abs() < 1.0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client scroll did not update server scroll (host_scroll={host_scroll})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Switching back to Default restores the local workspace intact.
    client_ed.update(cx, |e, cx| {
        e.buffer_switcher_select_host(None, cx);
        assert_eq!(e.active.name, "local.rs");
        assert_eq!(e.layout.leaves().len(), 1);
        // Switching back to workstation restores the 2-pane remote split.
        e.buffer_switcher_select_host(Some("workstation"), cx);
        assert_eq!(e.layout.leaves().len(), 2);
    });

    // Client adds a split pane -> server adds the split pane and broadcasts back!
    client_ed.update(cx, |e, cx| {
        e.new_window_buffer(SplitAxis::Vertical, cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_3 = host_ed.read_with(cx, |e, _| e.layout.leaves().len() == 3);
        let client_has_3 = client_ed.read_with(cx, |e, _| e.layout.leaves().len() == 3);
        if host_has_3 && client_has_3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client split pane did not sync to server and back (host_has_3={host_has_3}, client_has_3={client_has_3})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client closes the newly added split pane -> server closes it and syncs back!
    client_ed.update(cx, |e, cx| {
        e.delete_window(cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_2 = host_ed.read_with(cx, |e, _| e.layout.leaves().len() == 2);
        let client_has_2 = client_ed.read_with(cx, |e, _| e.layout.leaves().len() == 2);
        if host_has_2 && client_has_2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client close pane did not sync to server and back"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client clicks '+' (new tab group) -> server creates a 2nd tab group without
    // stealing host focus, and client switches to the new tab group!
    let host_active_before = host_ed.read_with(cx, |e, _| e.active_workspace_idx);
    client_ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(NewBufferMenuAction::NewEmptyBuffer, cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_tabs = host_ed.read_with(cx, |e, _| e.workspace_tabs.len());
        let client_tabs = client_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
        let client_panes = client_ed.read_with(cx, |e, _| e.layout.leaves().len());
        if host_tabs == 2 && client_tabs == 2 && client_panes == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client '+' new tab group did not sync (host_tabs={host_tabs}, client_tabs={client_tabs}, client_panes={client_panes})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Host's own active tab group was not hijacked.
    assert_eq!(
        host_ed.read_with(cx, |e, _| e.active_workspace_idx),
        host_active_before
    );

    // Client switches back to Tab Group 1 via titlebar tab activation -> 2-pane split restored!
    client_ed.update(cx, |e, cx| {
        let tabs = e.titlebar_tabs();
        assert_eq!(tabs.len(), 2);
        assert!(!tabs[0].active);
        assert!(tabs[1].active);
        let first_target = tabs[0].target.clone();
        e.titlebar_tab_activate(&first_target, cx);
        assert_eq!(e.layout.leaves().len(), 2);
        let tabs_after = e.titlebar_tabs();
        assert!(tabs_after[0].active);
        assert!(!tabs_after[1].active);
    });

    // Running a Scheme function (like `compile` or a custom server command)
    // via M-x on the client executes ON THE SERVER and returns its echo / prompt!
    host_ed.update(cx, |e, _| {
        let _ = e.script.eval_collecting_within(
            r#"(define (server-only-greet) (message (string-append "hello-from-server:" (current-buffer))))"#,
            Duration::from_secs(2),
        );
    });
    client_ed.update(cx, |e, cx| {
        e.open_minibuffer(
            "M-x ",
            MinibufferPurpose::ExecuteCommand,
            "server-only-greet",
            cx,
        );
        e.mb_submit(cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let got_echo = client_ed.read_with(cx, |e, _| {
            e.status.as_ref().starts_with("hello-from-server:")
        });
        if got_echo {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "remote M-x function did not execute on server (status={:?})",
            client_ed.read_with(cx, |e, _| e.status.to_string())
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Clean shutdown.
    client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
    host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
}

#[gpui::test]
fn client_new_tab_group_spawn_terminal_open_file_and_close_preserve_host_tabs(
    cx: &mut gpui::TestAppContext,
) {
    test_context(cx);
    let host_ed = cx.new(Editor::new);
    let client_ed = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

    let tmp =
        std::env::temp_dir().join(format!("macros-mux-tab-groups-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let remote_file = tmp.join("extra.rs");
    std::fs::write(&remote_file, "pub fn extra() {}\n").unwrap();

    // Host starts in single-workspace, single-pane mode with 3 Primary local
    // buffers (`a.rs`, `b.rs` active, `c.rs`) plus `*multiplexer-log*`.
    let pair_uri = host_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("a.rs".into(), None, "a\n"));
        e.switch_to_doc(make_document("b.rs".into(), None, "b\n"));
        e.switch_to_doc(make_document("c.rs".into(), None, "c\n"));
        e.switch_to_buffer("b.rs", cx);
        e.append_to_log_buffer("*multiplexer-log*", "host booted");

        assert_eq!(e.workspace_tabs.len(), 1);
        let initial_tabs: Vec<String> = e
            .titlebar_tabs()
            .into_iter()
            .map(|t| t.label.to_string())
            .collect();
        assert_eq!(
            initial_tabs,
            vec!["a.rs", "b.rs", "c.rs"],
            "*multiplexer-log* must not appear as a primary tab"
        );

        // Define a custom Scheme command for testing synchronous command tab groups.
        let _ = e.script.eval_collecting_within(
            r#"(define (open-test-dash) (render-buffer "*test-dash*" "test-dash-mode" "DASH\n" '()))"#,
            Duration::from_secs(2),
        );

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "pair-only".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        let (pairing, _) = e
            .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
            .unwrap();
        pairing.uri
    });

    client_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("local.rs".into(), None, "local"));
        e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = client_ed.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("workstation")
                .is_some_and(|c| c.connected && c.remote_buffers.len() >= 3)
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "client did not receive buffers");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client opens the host (single-workspace mode): sees [a.rs, b.rs, c.rs].
    client_ed.update(cx, |e, cx| {
        e.buffer_switcher_select_host(Some("workstation"), cx);
        let client_tabs: Vec<String> = e
            .titlebar_tabs()
            .into_iter()
            .map(|t| t.label.to_string())
            .collect();
        assert_eq!(client_tabs, vec!["a.rs", "b.rs", "c.rs"]);
    });

    // 1. Client clicks '+' to create a new empty buffer tab group!
    //    Host MUST keep ALL existing tabs [a.rs, b.rs, c.rs] visible AND keep
    //    host focus on b.rs; client MUST switch to the new [No Name] tab!
    client_ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(NewBufferMenuAction::NewEmptyBuffer, cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_tabs: Vec<String> = host_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect()
        });
        let client_active = client_ed.read_with(cx, |e, _| e.active.name.clone());
        let client_tabs: Vec<String> = client_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect()
        });
        if host_tabs == vec!["a.rs", "b.rs", "c.rs", "[No Name]"]
            && client_tabs == vec!["a.rs", "b.rs", "c.rs", "[No Name]"]
            && client_active == "workstation:[No Name]"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "existing host tabs were hidden or client switched to wrong tab (host_tabs={host_tabs:?}, client_tabs={client_tabs:?}, client_active={client_active})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

    // 2. Client spawns a terminal via SpawnTerminal AND opens a remote file via
    //    OpenFile while structured tab groups are active: BOTH must immediately
    //    appear in the host's and client's tab bars!
    client_ed.update(cx, |e, cx| {
        e.multiplexer_spawn_remote_terminal("workstation", None, cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_5 = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len() == 5);
        let client_in_term_group = client_ed.read_with(cx, |e, _| {
            e.active_remote_tab_group().is_some()
                && e.titlebar_tabs().len() == 5
                && e.titlebar_tabs().iter().any(|t| t.active)
        });
        if host_has_5 && client_in_term_group {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "SpawnTerminal did not appear in host/client tab bars (host={:?}, client={:?})",
            host_ed.read_with(cx, |e, _| e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect::<Vec<_>>()),
            client_ed.read_with(cx, |e, _| e
                .titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect::<Vec<_>>())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Spawned host terminal must be in `term` major mode (not `fundamental`).
    host_ed.read_with(cx, |e, _| {
        let term_doc = e
            .docs()
            .find(|d| d.special.as_deref() == Some("term"))
            .expect("spawned terminal doc");
        assert_eq!(term_doc.modes.major(), "term");
    });

    client_ed.update(cx, |e, cx| {
        e.multiplexer_open_remote_file("workstation", &remote_file.to_string_lossy(), cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_extra = host_ed.read_with(cx, |e, _| {
            e.titlebar_tabs().iter().any(|t| t.label == "extra.rs")
        });
        let client_has_extra = client_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .iter()
                .any(|t| t.label == "extra.rs" && t.active)
        });
        if host_has_extra && client_has_extra {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OpenFile did not appear in host/client tab bars"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // 3. Client opens a Scratch tab group (`show_non_primary: true`) AND a
    //    Command tab group (`open-test-dash`): both must appear on BOTH host
    //    and client without stealing host focus from `b.rs`.
    client_ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(NewBufferMenuAction::Scratch, cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_scratch = host_ed.read_with(cx, |e, _| {
            e.titlebar_tabs().iter().any(|t| t.label == "*scratch*")
        });
        let client_has_scratch = client_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .iter()
                .any(|t| t.label == "*scratch*" && t.active)
        });
        if host_has_scratch && client_has_scratch {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "*scratch* tab group did not sync show_non_primary to client"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    client_ed.update(cx, |e, cx| {
        e.new_workspace_tab_with_action(
            NewBufferMenuAction::Command {
                name: "open-test-dash".into(),
                arg: None,
            },
            cx,
        );
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_has_dash = host_ed.read_with(cx, |e, _| {
            e.titlebar_tabs().iter().any(|t| t.label == "*test-dash*")
        });
        let client_has_dash = client_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .iter()
                .any(|t| t.label == "*test-dash*" && t.active)
        });
        if host_has_dash && client_has_dash {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Command new tab group did not run synchronously inside target tab group"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Host focus STILL remained on `b.rs` throughout!
    assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

    // 4. Client closes the `extra.rs` remote tab group via titlebar close:
    //    host removes that workspace tab cleanly without leaving duplicates!
    let tabs_before_close = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
    client_ed.update(cx, |e, cx| {
        let target = e
            .titlebar_tabs()
            .into_iter()
            .find(|t| t.label == "extra.rs")
            .expect("extra.rs tab")
            .target;
        e.titlebar_tab_close(&target, cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_tabs: Vec<String> = host_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect()
        });
        let client_tabs: Vec<String> = client_ed.read_with(cx, |e, _| {
            e.titlebar_tabs()
                .into_iter()
                .map(|t| t.label.to_string())
                .collect()
        });
        if host_tabs.len() == tabs_before_close - 1
            && !host_tabs.iter().any(|l| l == "extra.rs")
            && !client_tabs.iter().any(|l| l == "extra.rs")
            && host_tabs.iter().filter(|l| l.as_str() == "b.rs").count() == 1
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closing remote tab group left ghost/duplicate tabs (host={host_tabs:?}, client={client_tabs:?})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(host_ed.read_with(cx, |e, _| e.active.name.clone()), "b.rs");

    client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
    host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn client_eval_and_split_on_unattached_buffer_do_not_hijack_host_tab(
    cx: &mut gpui::TestAppContext,
) {
    test_context(cx);
    let host_ed = cx.new(Editor::new);
    let client_ed = cx.new(Editor::new);

    let transport =
        Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());

    // Host is in single-workspace single-pane mode with `a.rs` (inactive) and `b.rs` (active).
    let pair_uri = host_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("a.rs".into(), None, "fn a() {}\n"));
        e.switch_to_doc(make_document("b.rs".into(), None, "fn b() {}\n"));
        let _ = e.script.eval_collecting_within(
            r#"(define (echo-current) (message (string-append "buf=" (current-buffer))))"#,
            Duration::from_secs(2),
        );
        assert_eq!(e.workspace_tabs.len(), 1);
        assert_eq!(e.active.name, "b.rs");

        e.start_multiplexer_host(
            transport.clone(),
            AuthPolicy::Token {
                token: "pair-only".into(),
                level: AccessLevel::Owner,
            },
            "workstation".into(),
            cx,
        );
        let (pairing, _) = e
            .multiplexer_host_create_pairing(AccessLevel::Owner, cx)
            .unwrap();
        pairing.uri
    });

    client_ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("local.rs".into(), None, "local"));
        e.multiplexer_pair_and_connect(pair_uri, Some("workstation".into()), cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = client_ed.read_with(cx, |e, _| {
            e.multiplexer_clients
                .connections
                .get("workstation")
                .is_some_and(|c| c.connected && c.remote_buffers.len() >= 2)
        });
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "client did not connect");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client opens `a.rs` (which is inactive on the host!).
    client_ed.update(cx, |e, cx| {
        e.multiplexer_open_remote_buffer("workstation", "a.rs", cx);
        assert_eq!(e.active.name, "workstation:a.rs");
    });

    // 1. Client runs `M-x echo-current` on `a.rs`: MUST report `buf=a.rs` to
    //    client without overwriting host's active pane (`b.rs`)!
    client_ed.update(cx, |e, cx| {
        e.open_minibuffer(
            "M-x ",
            MinibufferPurpose::ExecuteCommand,
            "echo-current",
            cx,
        );
        e.mb_submit(cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let got = client_ed.read_with(cx, |e, _| e.status.as_ref() == "buf=a.rs");
        if got {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client did not get buf=a.rs echo"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        host_ed.read_with(cx, |e, _| e.active.name.clone()),
        "b.rs",
        "EvalCommand on unattached remote buffer must not overwrite host active pane"
    );

    // 2. Client splits `a.rs` (`new_window_buffer`): host must promote `a.rs`
    //    and split `a.rs`'s tab group while leaving host's active `b.rs` tab
    //    single-pane and visible!
    client_ed.update(cx, |e, cx| {
        e.new_window_buffer(SplitAxis::Vertical, cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let host_tabs_len = host_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
        let client_panes = client_ed.read_with(cx, |e, _| e.layout.leaves().len());
        let client_tabs_len = client_ed.read_with(cx, |e, _| e.titlebar_tabs().len());
        if host_tabs_len == 2 && client_panes == 2 && client_tabs_len == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "split on unattached buffer did not sync (host_tabs={host_tabs_len}, client_panes={client_panes}, client_tabs={client_tabs_len})"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Host's own active tab group MUST still be single-pane `b.rs`, and `a.rs`
    // is in the other 2-pane split tab group!
    host_ed.read_with(cx, |e, _| {
        assert_eq!(e.active.name, "b.rs");
        assert_eq!(e.layout.leaves().len(), 1);
        let tabs = e.titlebar_tabs();
        assert_eq!(tabs.len(), 2);
        assert!(tabs.iter().any(|t| t.label == "b.rs" && t.active));
        assert!(tabs.iter().any(|t| t.buffers.len() == 2 && !t.active));
    });

    client_ed.update(cx, |e, cx| e.multiplexer_disconnect("workstation", cx));
    host_ed.update(cx, |e, cx| e.stop_multiplexer_host("done", cx));
}
