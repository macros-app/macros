use std::sync::{Arc, Mutex};

use rustty::{
    Cell, CellFlags, CellStyle, ClipboardPolicy, CursorShape, GridPoint, Hyperlink, InputEncoder,
    KeyEvent, KeyEventType, KeyModifiers, KittyKeyboardFlags, MouseButton, MouseEventKind,
    PromptMark, SelectionMode, ShellCommand, ShellIntegration, ShellKind, Side, StyleFlags,
    Terminal, TerminalCallbacks, TerminalColor, TerminalConfiguration, TerminalEvent, TerminalKey,
    TerminalRgb, TerminalSelection, TerminalSession, TerminalTheme, UnderlineStyle, UrlDetector,
    base64,
};

#[test]
fn cell_layout_unicode_split_utf8_and_combining_graphemes() {
    assert_eq!(std::mem::size_of::<Cell>(), 12);

    let mut term = Terminal::new(20, 5, 100);
    // Feed split 4-byte UTF-8 emoji (`🚀` = F0 9F 9A 80) across chunks + combining acute accent (`e` + U+0301)
    term.feed_str("Hi ");
    term.feed(&[0xF0, 0x9F]);
    term.feed(&[0x9A, 0x80]);
    term.feed_str(" 日本");
    term.feed_str("e\u{0301}!");

    let snap = term.snapshot(true);
    assert_eq!(snap.row_text(0), "Hi 🚀 日本e\u{0301}!");

    let row0 = &snap.lines[0];
    assert!(row0.cells[3].is_wide()); // 🚀 lead
    assert!(row0.cells[4].is_wide_spacer()); // 🚀 spacer
    assert!(row0.cells[6].is_wide()); // 日 lead
    assert!(row0.cells[7].is_wide_spacer()); // 日 spacer
    assert!(row0.cells[10].flags.contains(CellFlags::HAS_GRAPHEME));
    assert_eq!(snap.graphemes.get(row0.cells[10].codepoint), "e\u{0301}");
}

#[test]
fn modern_sgr_truecolor_colon_subparams_and_underline_styles() {
    let mut term = Terminal::new(40, 5, 100);
    term.feed_str("\x1b[1;3;4:3;38:2::255:128:64;58:2::10:20:30;48;5;236mA\x1b[0mB");

    let snap = term.snapshot(true);
    let cell_a = snap.lines[0].cells[0];
    let style_a = snap.styles.get(cell_a.style_id);
    assert!(style_a.flags.contains(StyleFlags::BOLD));
    assert!(style_a.flags.contains(StyleFlags::ITALIC));
    assert_eq!(style_a.underline_style, UnderlineStyle::Curly);
    assert_eq!(style_a.foreground, TerminalColor::Rgb(255, 128, 64));
    assert_eq!(style_a.underline_color, TerminalColor::Rgb(10, 20, 30));
    assert_eq!(style_a.background, TerminalColor::Palette(236));

    let cell_b = snap.lines[0].cells[1];
    assert_eq!(cell_b.style_id, 0);
    assert_eq!(snap.styles.get(cell_b.style_id), CellStyle::DEFAULT);
}

#[test]
fn alt_screen_and_scroll_regions() {
    let mut term = Terminal::new(10, 4, 100);
    term.feed_str("MAIN-0\r\nMAIN-1");
    let saved_row = term.active_screen().cursor.row;
    let saved_col = term.active_screen().cursor.col;

    term.feed_str("\x1b[?1049h");
    assert!(term.modes.alternate_screen);
    term.feed_str("ALT-VIEW");
    assert_eq!(term.snapshot(true).row_text(0), "ALT-VIEW");

    term.feed_str("\x1b[?1049l");
    assert!(!term.modes.alternate_screen);
    assert_eq!(term.snapshot(true).row_text(0), "MAIN-0");
    assert_eq!(term.snapshot(true).row_text(1), "MAIN-1");
    assert_eq!(term.active_screen().cursor.row, saved_row);
    assert_eq!(term.active_screen().cursor.col, saved_col);

    // DECSTBM scroll region (rows 2..3, 1-based) keeps header row 0 and footer row 3 fixed.
    let mut rterm = Terminal::new(10, 4, 100);
    rterm.feed_str("HDR\r\nL1\r\nL2\r\nFTR");
    rterm.feed_str("\x1b[2;3r");
    rterm.feed_str("\x1b[3;1H\r\nL3");
    let rsnap = rterm.snapshot(true);
    assert_eq!(rsnap.row_text(0), "HDR");
    assert_eq!(rsnap.row_text(1), "L2");
    assert_eq!(rsnap.row_text(2), "L3");
    assert_eq!(rsnap.row_text(3), "FTR");
}

#[test]
fn soft_wrap_reflow_scrollback_and_selection() {
    let mut term = Terminal::new(10, 4, 100);
    term.feed_str("0123456789ABCDEF");

    assert_eq!(term.snapshot(true).row_text(0), "0123456789");
    assert!(term.snapshot(true).lines[0].is_wrapped);
    assert_eq!(term.snapshot(true).row_text(1), "ABCDEF");
    assert!(!term.snapshot(true).lines[1].is_wrapped);

    // Widen to 20 columns -> joins back onto a single unwrapped row.
    term.resize(20, 4, 0, 0);
    assert_eq!(term.snapshot(true).row_text(0), "0123456789ABCDEF");
    assert!(!term.snapshot(true).lines[0].is_wrapped);

    // Shrink to 6 columns -> re-wraps into 3 rows (6 + 6 + 4).
    term.resize(6, 4, 0, 0);
    assert_eq!(term.snapshot(true).row_text(0), "012345");
    assert_eq!(term.snapshot(true).row_text(1), "6789AB");
    assert_eq!(term.snapshot(true).row_text(2), "CDEF");

    // Selection across soft-wrapped rows joins seamlessly without bogus newlines.
    let sel = TerminalSelection::new(
        GridPoint::new(0, 0),
        GridPoint::new(2, 3),
        SelectionMode::Character,
    );
    assert_eq!(
        sel.extract_text(term.active_screen(), &term.graphemes),
        "0123456789ABCDEF"
    );

    // Pointer Side-based selection: single click with no drag is empty; dragging Left..Right selects.
    let mut ptr_sel =
        TerminalSelection::start_at(GridPoint::new(0, 0), Side::Left, SelectionMode::Character);
    assert!(ptr_sel.resolved_range(6).is_none());
    ptr_sel.update(GridPoint::new(0, 3), Side::Right);
    assert_eq!(
        ptr_sel.extract_text(term.active_screen(), &term.graphemes),
        "0123"
    );
}

#[test]
fn synchronized_output_mode_2026_freezes_snapshot() {
    let mut term = Terminal::new(20, 3, 100);
    term.feed_str("Frame 1");
    assert_eq!(term.snapshot(true).row_text(0), "Frame 1");

    term.feed_str("\x1b[?2026h\x1b[2J\x1b[HPartial...");
    assert!(term.modes.synchronized_output);
    assert_eq!(term.snapshot(true).row_text(0), "Frame 1");

    term.feed_str("Frame 2\x1b[?2026l");
    assert!(!term.modes.synchronized_output);
    assert_eq!(term.snapshot(true).row_text(0), "Partial...Frame 2");
}

#[test]
fn kitty_keyboard_protocol_and_input_encoder() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let resp_cb = Arc::clone(&responses);
    let mut term = Terminal::with_configuration(
        TerminalConfiguration::default(),
        TerminalCallbacks {
            on_response_bytes: Some(Box::new(move |bytes| {
                resp_cb
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&bytes).into_owned());
            })),
            ..TerminalCallbacks::default()
        },
    );

    term.feed_str("\x1b[>3u\x1b[?u");
    assert_eq!(
        term.active_kitty_keyboard(),
        KittyKeyboardFlags::DISAMBIGUATE.union(KittyKeyboardFlags::REPORT_EVENT_TYPES)
    );
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?3u");

    let ev = KeyEvent {
        key: TerminalKey::Char('a'),
        modifiers: KeyModifiers::SHIFT.union(KeyModifiers::CONTROL),
        event_type: KeyEventType::Release,
        text: None,
        shifted_key: None,
        base_layout_key: None,
    };
    let kitty_bytes = InputEncoder::encode_key(&ev, &term.modes, term.active_kitty_keyboard());
    assert_eq!(String::from_utf8(kitty_bytes).unwrap(), "\x1b[97;6:3u");

    term.feed_str("\x1b[<1u");
    assert!(term.active_kitty_keyboard().is_empty());
    let ctrl_c = InputEncoder::encode_key(
        &KeyEvent::new(TerminalKey::Char('c'), KeyModifiers::CONTROL),
        &term.modes,
        KittyKeyboardFlags::EMPTY,
    );
    assert_eq!(ctrl_c, vec![0x03]);

    // SGR 1006 mouse & bracketed paste 2004
    term.feed_str("\x1b[?1000;1006;2004h");
    let mouse_bytes = InputEncoder::encode_mouse(
        MouseButton::Left,
        MouseEventKind::Press,
        4,
        9,
        KeyModifiers::EMPTY,
        &term.modes,
    );
    assert_eq!(String::from_utf8(mouse_bytes).unwrap(), "\x1b[<0;5;10M");

    let paste_bytes = InputEncoder::encode_paste("hello\x1b[201~world", &term.modes);
    assert_eq!(
        String::from_utf8(paste_bytes).unwrap(),
        "\x1b[200~helloworld\x1b[201~"
    );
}

#[test]
fn osc_protocols_and_kitty_graphics() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let titles = Arc::new(Mutex::new(Vec::<String>::new()));
    let cwds = Arc::new(Mutex::new(Vec::<String>::new()));
    let prompts = Arc::new(Mutex::new(Vec::<(PromptMark, usize)>::new()));
    let clipboards = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));

    let r_cb = Arc::clone(&responses);
    let t_cb = Arc::clone(&titles);
    let c_cb = Arc::clone(&cwds);
    let p_cb = Arc::clone(&prompts);
    let cl_cb = Arc::clone(&clipboards);

    let mut term = Terminal::with_configuration(
        TerminalConfiguration {
            cols: 80,
            rows: 10,
            clipboard_policy: ClipboardPolicy::Allow,
            ..TerminalConfiguration::default()
        },
        TerminalCallbacks {
            on_response_bytes: Some(Box::new(move |b| {
                r_cb.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&b).into_owned());
            })),
            on_title_change: Some(Box::new(move |t| t_cb.lock().unwrap().push(t))),
            on_working_directory_change: Some(Box::new(move |d| c_cb.lock().unwrap().push(d))),
            on_prompt_event: Some(Box::new(move |m, l| p_cb.lock().unwrap().push((m, l)))),
            on_clipboard_request: Some(Box::new(move |s, d| cl_cb.lock().unwrap().push((s, d)))),
            ..TerminalCallbacks::default()
        },
    );

    let clip_b64 = base64::encode(b"copied-from-tty");
    term.feed_str("\x1b]2;Rustty Shell\x07");
    term.feed_str("\x1b]7;file://macbook.local/Users/kyle/my%20workspace\x07");
    term.feed_str("\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07");
    term.feed_str("\x1b]8;id=link1;https://example.com\x1b\\Click\x1b]8;;\x1b\\\r\n");
    term.feed_str("\x1b]133;D;0\x07");
    term.feed_str(&format!("\x1b]52;c;{clip_b64}\x07"));

    assert_eq!(*titles.lock().unwrap(), vec!["Rustty Shell"]);
    assert_eq!(*cwds.lock().unwrap(), vec!["/Users/kyle/my workspace"]);
    assert_eq!(
        term.working_directory.as_deref(),
        Some("/Users/kyle/my workspace")
    );
    assert_eq!(term.prompt_line_indices(), vec![0]);
    let prompt_list = prompts.lock().unwrap();
    assert_eq!(prompt_list.len(), 4);
    assert_eq!(
        prompt_list.last().unwrap().0,
        PromptMark::CommandFinished { exit_code: Some(0) }
    );
    assert_eq!(
        *clipboards.lock().unwrap(),
        vec![("c".to_string(), Some("copied-from-tty".to_string()))]
    );

    let snap = term.snapshot(true);
    let link_id = snap.lines[1].cells[0].hyperlink_id;
    assert_ne!(link_id, 0);
    assert_eq!(
        snap.hyperlinks.get(link_id),
        Some(&Hyperlink::new(
            Some("link1".to_string()),
            "https://example.com"
        ))
    );

    // Kitty Graphics Protocol chunked transfer (`m=1` then `m=0`) + immediate display (`a=T`)
    let raw_pixels = vec![255u8, 0, 0, 255, 0, 255, 0, 255];
    let b64 = base64::encode(&raw_pixels);
    let mid = b64.len() / 2;
    term.feed_str(&format!(
        "\x1b_Ga=T,f=32,s=2,v=1,i=42,m=1;{}\x1b\\",
        &b64[..mid]
    ));
    term.feed_str(&format!("\x1b_Gm=0;{}\x1b\\", &b64[mid..]));

    assert_eq!(
        term.graphics.images.get(&42).unwrap().data.as_slice(),
        raw_pixels.as_slice()
    );
    assert_eq!(term.graphics.placements.len(), 1);
    assert_eq!(term.graphics.placements[0].image_id, 42);
    assert!(
        responses
            .lock()
            .unwrap()
            .iter()
            .any(|r| r == "\x1b_Gi=42;OK\x1b\\")
    );

    // XTVERSION, DA1 & DECRQM queries
    term.feed_str("\x1b[>q\x1b[c\x1b[?2026$p");
    let all = responses.lock().unwrap().join("");
    assert!(all.contains("\x1bP>|Rustty "));
    assert!(all.contains("\x1b[?62;4;22c"));
    assert!(all.contains("\x1b[?2026;2$y"));
}

#[test]
fn xtwinops_decrqss_url_detector_and_shell_integration() {
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let r_cb = Arc::clone(&replies);
    let mut term = Terminal::with_configuration(
        TerminalConfiguration {
            cols: 100,
            rows: 30,
            ..TerminalConfiguration::default()
        },
        TerminalCallbacks {
            on_response_bytes: Some(Box::new(move |b| {
                r_cb.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&b).into_owned());
            })),
            ..TerminalCallbacks::default()
        },
    );

    term.resize(100, 30, 900, 540);
    term.feed_str("\x1b[14t\x1b[16t\x1b[18t");
    term.feed_str("\x1b[3;20r\x1b[5 q\x1bP$qr\x1b\\\x1bP$q q\x1b\\");

    let all = replies.lock().unwrap().join("");
    assert!(all.contains("\x1b[4;540;900t"));
    assert!(all.contains("\x1b[6;18;9t"));
    assert!(all.contains("\x1b[8;30;100t"));
    assert!(all.contains("\x1bP1$r3;20r\x1b\\"));
    assert!(all.contains("\x1bP1$r5 q\x1b\\"));

    let urls = UrlDetector::detect_urls(
        "See (https://en.wikipedia.org/wiki/Scheme_(programming_language)), and http://localhost:8080/api.",
        0,
    );
    assert_eq!(urls.len(), 2);
    assert_eq!(
        urls[0].url,
        "https://en.wikipedia.org/wiki/Scheme_(programming_language)"
    );
    assert_eq!(urls[1].url, "http://localhost:8080/api");

    let tmp = std::env::temp_dir().join(format!("rustty-test-si-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    let zsh_cmd = ShellIntegration::apply(
        ShellCommand::command("/bin/zsh", vec!["-l".into()], None, Default::default()),
        Some(&tmp),
    );
    assert_eq!(
        zsh_cmd
            .environment
            .get("RUSTTY_SHELL_INTEGRATION")
            .map(String::as_str),
        Some("1")
    );
    assert!(
        zsh_cmd
            .environment
            .get("ZDOTDIR")
            .is_some_and(|p| p.ends_with("zsh"))
    );
    assert!(tmp.join("zsh/.zshrc").exists());

    let bash_cmd = ShellIntegration::apply(
        ShellCommand::command("/bin/bash", vec!["-l".into()], None, Default::default()),
        Some(&tmp),
    );
    assert_eq!(
        bash_cmd.arguments.first().map(String::as_str),
        Some("--rcfile")
    );
    assert!(tmp.join("bash/rustty.bashrc").exists());

    let fish_cmd = ShellIntegration::apply(
        ShellCommand::command("/opt/homebrew/bin/fish", vec![], None, Default::default()),
        Some(&tmp),
    );
    assert!(
        fish_cmd
            .environment
            .get("XDG_DATA_DIRS")
            .is_some_and(|d| d.contains(&tmp.to_string_lossy().to_string()))
    );
    assert!(
        tmp.join("fish/fish/vendor_conf.d/rustty-integration.fish")
            .exists()
    );

    // Non-interactive `-c` commands are untouched.
    let script_cmd = ShellIntegration::apply(
        ShellCommand::shell_script("echo hi", Some("/bin/zsh".into()), None, Default::default()),
        Some(&tmp),
    );
    assert!(!script_cmd.environment.contains_key("ZDOTDIR"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn public_embedding_api_themes_observers_styled_runs_and_reentrancy() {
    assert_eq!(
        TerminalRgb::from_hex_str("#1A1B26"),
        Some(TerminalRgb::from_hex(0x1A1B26))
    );
    assert_eq!(
        TerminalRgb::from_hex_str("1A1B26").unwrap().to_hex_string(),
        "#1a1b26"
    );
    assert_eq!(TerminalRgb::from_hex_str("bad"), None);
    assert!(TerminalTheme::built_in_themes().len() >= 6);

    let mut theme = TerminalTheme::tokyo_night();
    theme.bold_is_bright = true;
    let config = TerminalConfiguration {
        cols: 40,
        rows: 6,
        max_scrollback: 100,
        theme: theme.clone(),
        cursor_shape: CursorShape::Bar,
        clipboard_policy: ClipboardPolicy::WriteOnly,
        ..TerminalConfiguration::default()
    };
    let session = Arc::new(TerminalSession::new(config));
    assert_eq!(session.cols(), 40);
    assert_eq!(session.rows(), 6);
    assert_eq!(session.snapshot().cursor.shape, CursorShape::Bar);

    let obs1_events = Arc::new(Mutex::new(Vec::<TerminalEvent>::new()));
    let obs2_events = Arc::new(Mutex::new(Vec::<TerminalEvent>::new()));
    let o1 = Arc::clone(&obs1_events);
    let o2 = Arc::clone(&obs2_events);
    let sess_reentrant = Arc::clone(&session);

    // Observer 1 calls `session.snapshot()` inside its callback to verify lock-free delivery (no deadlock).
    let token1 = session.add_observer(move |ev| {
        let _ = sess_reentrant.snapshot();
        o1.lock().unwrap().push(ev);
    });
    let token2 = session.add_observer(move |ev| {
        o2.lock().unwrap().push(ev);
    });

    let b64 = base64::encode(b"copied");
    session.feed_str("\x1b]133;A\x07prompt> \x1b[1;31mhello_world\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x07\r\n");
    session.feed_str("\x1b]133;A\x07second line\r\n");
    session.feed_str(&format!(
        "\x1b]52;c;{b64}\x07\x1b]52;c;?\x07\x1b]2;Done\x07"
    ));

    token2.cancel();

    assert!(
        obs1_events
            .lock()
            .unwrap()
            .contains(&TerminalEvent::TitleChanged("Done".into()))
    );
    assert!(
        obs2_events
            .lock()
            .unwrap()
            .contains(&TerminalEvent::TitleChanged("Done".into()))
    );
    assert!(
        obs1_events
            .lock()
            .unwrap()
            .contains(&TerminalEvent::ClipboardWrite {
                selection: "c".into(),
                text: "copied".into()
            })
    );
    // WriteOnly suppresses clipboard queries.
    assert!(
        !obs1_events
            .lock()
            .unwrap()
            .contains(&TerminalEvent::ClipboardQuery {
                selection: "c".into()
            })
    );

    let obs2_before = obs2_events.lock().unwrap().len();
    session.feed_str("\x07");
    assert!(obs1_events.lock().unwrap().contains(&TerminalEvent::Bell));
    assert_eq!(obs2_events.lock().unwrap().len(), obs2_before);
    token1.cancel();

    let snap = session.snapshot();
    assert!(snap.visible_text().contains("hello_world"));
    let runs = snap.styled_runs_for_row(0, None, None);
    assert!(runs.iter().any(|r| {
        r.text == "hello_world"
            && r.flags.contains(StyleFlags::BOLD)
            && r.foreground == theme.palette.colors[9]
    }));
    assert!(runs.iter().any(|r| {
        r.text == "link"
            && r.hyperlink
                .as_ref()
                .is_some_and(|h| h.uri == "https://example.com")
    }));
    assert_eq!(
        snap.hyperlink(20, 0).map(|h| h.uri.as_str()),
        Some("https://example.com")
    );

    let word_sel = session.word_selection(GridPoint::new(0, 11));
    assert_eq!(session.extract_selection(&word_sel), "hello_world");

    assert_eq!(session.next_prompt_line(0), Some(1));
    assert_eq!(session.previous_prompt_line(1), Some(0));

    // Live theme switch & OSC 111 reset uses active theme.
    session.set_theme(TerminalTheme::nord());
    assert_eq!(
        session.snapshot().palette.default_background,
        TerminalTheme::nord().palette.default_background
    );
    session.feed_str("\x1b]11;#112233\x07\x1b]111\x07");
    assert_eq!(
        session.snapshot().palette.default_background,
        TerminalTheme::nord().palette.default_background
    );
}

#[test]
fn vt_high_throughput_stream_and_scrollback_ring() {
    let mut term = Terminal::new(120, 40, 5_000);
    let line = "\x1b[38;2;130;170;255m[INFO]\x1b[0m rustty throughput test line 0123456789 abcdefghijklmnopqrstuvwxyz\r\n";
    let mut payload = Vec::with_capacity(1024 * 1024);
    while payload.len() < 1024 * 1024 {
        payload.extend_from_slice(line.as_bytes());
    }

    term.feed(&payload);
    assert_eq!(term.active_screen().scrollback.len(), 5_000);
    assert!(term.snapshot(true).row_text(0).contains("[INFO]"));

    // Scroll back into history and back down to live bottom.
    term.scroll_display(100);
    assert_eq!(term.display_offset(), 100);
    term.scroll_to_bottom();
    assert_eq!(term.display_offset(), 0);
}

#[test]
fn osc133_exit_code_survives_immediate_next_prompt_and_extracts_output() {
    let mut term = Terminal::new(80, 10, 100);
    // Shell emits: prompt A -> cmd B -> C -> output -> D;0 immediately followed by A on same row.
    term.feed(
        b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\x1b]133;C\x07\r\nhi there\r\nsecond line\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
    );
    assert_eq!(term.last_exit_code(), Some(0));
    let prompts = term.prompt_line_indices();
    assert_eq!(prompts, vec![0, 3]);
    let row0 = term.active_screen().row_at_absolute_line(0).unwrap();
    assert_eq!(row0.command_exit_code, Some(0));
    assert_eq!(
        term.last_command_output().as_deref(),
        Some("hi there\nsecond line")
    );

    // Non-zero exit code on the second prompt.
    term.feed(b"\x1b]133;B\x07false\x1b]133;C\x07\r\nerr\r\n\x1b]133;D;42\x07\x1b]133;A\x07$ ");
    assert_eq!(term.last_exit_code(), Some(42));
    let row3 = term.active_screen().row_at_absolute_line(3).unwrap();
    assert_eq!(row3.command_exit_code, Some(42));
    assert_eq!(term.last_command_output().as_deref(), Some("err"));
}

#[test]
fn osc633_and_osc133_report_executed_shell_command_lines() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_cb = Arc::clone(&seen);
    let session = TerminalSession::with_size(80, 24, 100);
    let _obs = session.add_observer(move |ev| {
        if let TerminalEvent::CommandChanged(cmd) = ev {
            seen_cb.lock().unwrap().push(cmd);
        }
    });

    // OSC 633;E with escaped semicolon + VS Code nonce.
    session.feed_str("\x1b]633;E;echo a\\x3b echo b;deadbeef1234\x07");
    assert_eq!(session.last_command().as_deref(), Some("echo a; echo b"));

    // OSC 133;C with cmdline_url parameter (Kitty/Ghostty spec).
    session.feed_str("\x1b]133;C;cmdline_url=cargo%20test%20-p%20rustty\x07");
    assert_eq!(
        session.last_command().as_deref(),
        Some("cargo test -p rustty")
    );

    let events = seen.lock().unwrap().clone();
    assert_eq!(events, vec!["echo a; echo b", "cargo test -p rustty"]);
}

#[test]
fn scroll_to_absolute_line_centers_target_row() {
    let mut term = Terminal::new(40, 10, 200);
    for i in 0..50 {
        term.feed(format!("row-{i:02}\r\n").as_bytes());
    }
    term.scroll_to_absolute_line(10);
    let snap = term.snapshot(true);
    let top = snap.scrollback_count.saturating_sub(snap.display_offset);
    assert!(top <= 10 && 10 < top + snap.rows);
}

#[cfg(unix)]
#[test]
fn live_unix_pty_streams_output_osc7_and_exit_status() {
    let session = TerminalSession::with_size(80, 24, 1_000);
    let exit_code = Arc::new(Mutex::new(None::<i32>));
    let cwd = Arc::new(Mutex::new(None::<String>));
    let e_cb = Arc::clone(&exit_code);
    let c_cb = Arc::clone(&cwd);

    let _obs = session.add_observer(move |ev| match ev {
        TerminalEvent::ProcessExited { exit_code: code } => {
            *e_cb.lock().unwrap() = Some(code);
        }
        TerminalEvent::WorkingDirectoryChanged(dir) => {
            *c_cb.lock().unwrap() = Some(dir);
        }
        _ => {}
    });

    let cmd = ShellCommand::shell_script(
        r#"printf '\033]7;file://localhost/tmp\007Hello from Rustty PTY!\r\n'"#,
        Some("/bin/sh".into()),
        None,
        Default::default(),
    );
    session.start(&cmd, 8, 16).expect("spawn unix pty");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if exit_code.lock().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert_eq!(*exit_code.lock().unwrap(), Some(0));
    assert!(!session.search("Hello from Rustty PTY!", false).is_empty());
    assert_eq!(
        session
            .working_directory()
            .as_deref()
            .or(cwd.lock().unwrap().as_deref()),
        Some("/tmp")
    );
}

#[test]
fn kitty_graphics_anonymous_transmit_suppresses_reply() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r_cb = Arc::clone(&responses);
    let mut term = Terminal::with_configuration(
        TerminalConfiguration::default(),
        TerminalCallbacks {
            on_response_bytes: Some(Box::new(move |b| {
                r_cb.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&b).into_owned());
            })),
            ..TerminalCallbacks::default()
        },
    );

    let b64 = base64::encode(&[255u8, 0, 0, 0, 255, 0]);
    // Anonymous transmit (no `i=`) must store/place the image without writing a reply to stdin.
    term.feed_str(&format!("\x1b_Ga=T,f=24,s=2,v=1;{b64}\x1b\\"));
    assert_eq!(term.graphics.placements.len(), 1);
    assert!(
        responses.lock().unwrap().is_empty(),
        "anonymous transmit must not emit unsolicited OK reply: {:?}",
        responses.lock().unwrap()
    );

    // Explicit `i=7` with default `q=0` emits `\x1b_Gi=7;OK\x1b\\`.
    term.feed_str(&format!("\x1b_Ga=T,f=24,s=2,v=1,i=7;{b64}\x1b\\"));
    assert_eq!(
        responses.lock().unwrap().as_slice(),
        &["\x1b_Gi=7;OK\x1b\\".to_string()]
    );

    // Explicit `i=8` with `q=1` suppresses OK reply.
    term.feed_str(&format!("\x1b_Ga=T,f=24,s=2,v=1,i=8,q=1;{b64}\x1b\\"));
    assert_eq!(responses.lock().unwrap().len(), 1);
}

#[test]
fn mouse_tracking_decrst_does_not_clobber_different_active_mode() {
    let mut term = Terminal::new(80, 24, 100);
    // Enable ButtonEvent (?1002h), then disable Normal (?1000l): ButtonEvent must stay active.
    term.feed_str("\x1b[?1002h\x1b[?1000l");
    assert_eq!(
        term.modes.mouse_tracking,
        rustty::MouseTrackingMode::ButtonEvent
    );
    // Disabling the actually active mode (?1002l) clears it.
    term.feed_str("\x1b[?1002l");
    assert_eq!(term.modes.mouse_tracking, rustty::MouseTrackingMode::None);
}

fn assert_wide_pair_invariants(screen: &rustty::ScreenBuffer) {
    let cols = screen.cols();
    for (r, row) in screen.lines.iter().enumerate() {
        assert_eq!(row.cells.len(), cols);
        for (c, cell) in row.cells.iter().enumerate() {
            if cell.is_wide() {
                assert!(
                    c + 1 < cols && row.cells[c + 1].is_wide_spacer(),
                    "orphan WIDE lead cell at ({r}, {c}) with cols={cols}"
                );
            }
            if cell.is_wide_spacer() {
                assert!(
                    c > 0 && row.cells[c - 1].is_wide(),
                    "orphan WIDE_SPACER cell at ({r}, {c}) with cols={cols}"
                );
            }
        }
    }
}

#[test]
fn encode_mouse_saturates_extreme_coordinates() {
    let mut modes = rustty::TerminalModes {
        mouse_tracking: rustty::MouseTrackingMode::AnyEvent,
        mouse_encoding: rustty::MouseEncoding::Sgr,
        ..Default::default()
    };

    let sgr = InputEncoder::encode_mouse(
        MouseButton::Left,
        MouseEventKind::Move,
        usize::MAX,
        usize::MAX,
        KeyModifiers::EMPTY,
        &modes,
    );
    assert!(!sgr.is_empty());

    modes.mouse_encoding = rustty::MouseEncoding::X10;
    let x10 = InputEncoder::encode_mouse(
        MouseButton::Left,
        MouseEventKind::Press,
        usize::MAX,
        usize::MAX,
        KeyModifiers::EMPTY,
        &modes,
    );
    assert!(x10.is_empty());
}

#[test]
fn encode_paste_strips_nested_bracketed_paste_end_markers() {
    let modes = rustty::TerminalModes {
        bracketed_paste: true,
        ..Default::default()
    };

    for payload in [
        "\x1b\x1b[201~[201~",
        "\x1b[\x1b[201~201~",
        "\x1b[\x1b[\x1b[201~201~201~evil",
    ] {
        let encoded = InputEncoder::encode_paste(payload, &modes);
        assert!(encoded.starts_with(b"\x1b[200~"));
        assert!(encoded.ends_with(b"\x1b[201~"));
        let inner = &encoded[6..encoded.len() - 6];
        assert!(
            !inner.windows(6).any(|w| w == b"\x1b[201~"),
            "bracketed paste inner payload still contained end marker for {payload:?}"
        );
    }
}

#[test]
fn wide_char_invariants_preserved_across_resize_to_one_col_and_alt_screen() {
    let mut term = Terminal::new(10, 4, 32);
    term.feed_str("$楿🚀ab");
    assert_wide_pair_invariants(&term.primary_screen);

    // Resizing primary screen to 1 column degrades wide glyphs cleanly without orphan spacers.
    term.resize(1, 10, 0, 0);
    assert_wide_pair_invariants(&term.primary_screen);
    assert_wide_pair_invariants(&term.alternate_screen);

    term.resize(8, 4, 0, 0);
    assert_wide_pair_invariants(&term.primary_screen);

    // Alternate screen clipping across a wide-char boundary must clear the truncated lead cell.
    term.feed_str("\x1b[?1049h");
    term.feed_str("a日b");
    assert_wide_pair_invariants(&term.alternate_screen);
    term.resize(2, 4, 0, 0);
    assert_wide_pair_invariants(&term.alternate_screen);
    assert!(term.alternate_screen.lines[0].cells[1].is_empty());
}

#[test]
fn wide_char_invariants_preserved_across_insert_delete_erase_and_margins() {
    // 1. Insert mode (`CSI 4 h`) + wide char + backspace onto spacer + insert.
    let mut term = Terminal::new(16, 6, 32);
    term.feed_str("\x1b[4h日\x08X");
    assert_wide_pair_invariants(&term.primary_screen);

    // 2. ICH (`@`) pushing a wide char onto the right margin.
    let mut term = Terminal::new(6, 3, 16);
    term.feed_str("abcd日");
    term.feed_str("\x1b[1;1H\x1b[1@");
    assert_wide_pair_invariants(&term.primary_screen);

    // 3. DCH (`P`), ECH (`X`), EL (`K`), ED (`J`) landing on the spacer half of a wide char.
    for seq in [
        "\x1b[1P", "\x1b[1X", "\x1b[0K", "\x1b[1K", "\x1b[0J", "\x1b[1J",
    ] {
        let mut t = Terminal::new(8, 3, 16);
        t.feed_str("a日b");
        // Move cursor onto column 3 (1-based), which is the WIDE_SPACER of `日`.
        t.feed_str("\x1b[1;3H");
        t.feed_str(seq);
        assert_wide_pair_invariants(&t.primary_screen);
    }

    // 4. Horizontal scroll margins (DECSLRM) scrolling rows that straddle margin edges.
    let mut term = Terminal::new(8, 4, 16);
    term.feed_str("a日日b\r\nc日日d");
    term.feed_str("\x1b[?69h\x1b[3;6s\x1b[1S\x1b[1T");
    assert_wide_pair_invariants(&term.primary_screen);
}

#[test]
fn scrolled_viewport_stays_anchored_while_streaming_output() {
    let mut term = Terminal::new(20, 4, 100);
    for i in 0..20 {
        term.feed_str(&format!("line-{i:02}\r\n"));
    }

    // At live bottom (`display_offset == 0`), new streaming output continues to auto-follow.
    assert_eq!(term.display_offset(), 0);
    term.feed_str("line-20\r\n");
    assert_eq!(term.display_offset(), 0);

    // Scroll up 6 lines into scrollback and capture what the user is reading.
    term.scroll_display(6);
    let expected_lines: Vec<String> = (0..4).map(|r| term.snapshot(true).row_text(r)).collect();
    let offset_before = term.display_offset();
    assert_eq!(offset_before, 6);

    // Stream new lines via newline, soft-wrap ASCII, wide-char wrap, and CSI S.
    for i in 21..30 {
        term.feed_str(&format!("line-{i:02}\r\n"));
    }
    // Soft-wrap a long ASCII line across 2 rows.
    term.feed_str("01234567890123456789wrapped\r\n");
    // Explicit CSI 2 S scroll-up.
    term.feed_str("\x1b[2S");

    let snap_after = term.snapshot(true);
    let actual_lines: Vec<String> = (0..4).map(|r| snap_after.row_text(r)).collect();
    assert_eq!(
        actual_lines, expected_lines,
        "scrolled viewport must remain anchored while stdout streams"
    );
    assert!(term.display_offset() > offset_before);
}

#[test]
fn scrolled_viewport_stays_anchored_when_scrollback_ring_evicts() {
    let mut term = Terminal::new(20, 3, 10);
    // Push more than 10 rows so the ring buffer is full and already evicting.
    for i in 0..20 {
        term.feed_str(&format!("row-{i:02}\r\n"));
    }
    assert_eq!(term.primary_screen.scrollback.len(), 10);

    term.scroll_display(4);
    let expected_lines: Vec<String> = (0..3).map(|r| term.snapshot(true).row_text(r)).collect();

    // Stream 3 more lines (evicting 3 oldest rows while our viewed rows still survive).
    for i in 20..23 {
        term.feed_str(&format!("row-{i:02}\r\n"));
    }
    assert_eq!(term.display_offset(), 7);
    let actual_lines: Vec<String> = (0..3).map(|r| term.snapshot(true).row_text(r)).collect();
    assert_eq!(actual_lines, expected_lines);

    // Stream 20 more lines: our viewed rows are eventually evicted, and offset clamps at max.
    for i in 23..43 {
        term.feed_str(&format!("row-{i:02}\r\n"));
    }
    assert_eq!(term.display_offset(), 10);
}

#[test]
fn csi_3j_resets_display_offset_even_when_followed_by_streaming_in_same_chunk() {
    let mut term = Terminal::new(20, 3, 100);
    for i in 0..15 {
        term.feed_str(&format!("old-{i:02}\r\n"));
    }
    term.scroll_display(5);
    assert_eq!(term.display_offset(), 5);

    // Clear scrollback (CSI 3 J) and immediately print new lines in the same feed chunk.
    term.feed_str("\x1b[3J\x1b[Hnew-0\r\nnew-1\r\nnew-2\r\nnew-3\r\n");
    assert_eq!(
        term.display_offset(),
        0,
        "clearing scrollback must return viewport to live bottom"
    );
}

#[test]
fn scrolling_works_smoothly_during_mode_2026_synchronized_output() {
    let mut term = Terminal::new(20, 3, 100);
    for i in 0..12 {
        term.feed_str(&format!("hist-{i:02}\r\n"));
    }
    // Live bottom shows hist-10, hist-11, "".
    assert_eq!(term.snapshot(true).row_text(0), "hist-10");

    // Case A: Enter Mode 2026, stream lines & partially redraw live screen, then scroll up from bottom.
    term.feed_str("\x1b[?2026h");
    term.feed_str("stream-1\r\nstream-2\r\nstream-3\r\n\x1b[2J\x1b[HPartial");
    assert!(term.modes.synchronized_output);
    // At offset 0, Mode 2026 still freezes the live screen tear-free.
    assert_eq!(term.snapshot(true).row_text(0), "hist-10");

    // User scrolls up 3 lines *during* Mode 2026: viewport updates immediately!
    term.scroll_display(3);
    let snap_during_bsu = term.snapshot(true);
    assert_eq!(snap_during_bsu.row_text(0), "hist-07");
    assert_eq!(snap_during_bsu.row_text(1), "hist-08");
    assert_eq!(snap_during_bsu.row_text(2), "hist-09");

    // End Mode 2026: viewport stays anchored on hist-07 with zero jump!
    term.feed_str("\x1b[?2026l");
    let snap_after_esu = term.snapshot(true);
    assert_eq!(snap_after_esu.row_text(0), "hist-07");
    assert_eq!(snap_after_esu.row_text(1), "hist-08");
    assert_eq!(snap_after_esu.row_text(2), "hist-09");

    // Case B: Already scrolled up before Mode 2026; stream + scroll during BSU; check zero jump.
    term.feed_str("\x1b[?2026hstream-4\r\nstream-5\r\n");
    assert_eq!(term.snapshot(true).row_text(0), "hist-07");
    term.scroll_display(2);
    assert_eq!(term.snapshot(true).row_text(0), "hist-05");
    term.feed_str("\x1b[?2026l");
    assert_eq!(term.snapshot(true).row_text(0), "hist-05");

    // Case C: Scroll all the way back down to bottom during Mode 2026 -> resumes following live bottom.
    term.feed_str("\x1b[?2026hstream-6\r\nstream-7\r\n");
    term.scroll_display(-100);
    assert_eq!(term.display_offset(), 0);
    term.feed_str("\x1b[?2026l");
    assert_eq!(term.display_offset(), 0);
}

#[test]
fn osc133_b_tracks_command_start_col_click_delta_and_clean_command_text() {
    let mut term = Terminal::new(80, 24, 100);
    term.feed_str("\x1b]133;A\x07user@host$ \x1b]133;B\x07cargo test --lib");

    assert_eq!(term.command_start_col_at(0), Some(11));
    assert_eq!(
        term.command_text_at_row(0).as_deref(),
        Some("cargo test --lib")
    );
    // Clicking prompt chrome (col < 11) must return None.
    assert_eq!(term.prompt_input_column_delta(0, 0), None);
    assert_eq!(term.prompt_input_column_delta(0, 10), None);
    // Cursor sits at col 27 (11 + 16); clicking col 11 moves left by 16.
    assert_eq!(term.prompt_input_column_delta(0, 11), Some(-16));
    assert_eq!(term.prompt_input_column_delta(0, 17), Some(-10));
    // Clicking past end of typed command clamps to col 27 (delta 0).
    assert_eq!(term.prompt_input_column_delta(0, 50), Some(0));

    // Once command execution starts (OSC 133;C), click-to-move is disabled on that row.
    term.feed_str("\x1b]133;C\x07\r\n");
    assert_eq!(term.prompt_input_column_delta(0, 12), None);
}

#[test]
fn osc51_shell_actions_parse_and_unescape_args() {
    let session = TerminalSession::with_size(80, 24, 100);
    let actions = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let cb = Arc::clone(&actions);
    let _obs = session.add_observer(move |ev| {
        if let TerminalEvent::ShellAction { verb, args } = ev {
            cb.lock().unwrap().push((verb, args));
        }
    });

    session.feed_str("\x1b]51;E;find-file;src/main.rs:42:7\x07");
    session.feed_str("\x1b]51;E;ediff;a\\x3b1.txt;b\\\\2.txt\x1b\\");
    // Malformed verb with space must be rejected.
    session.feed_str("\x1b]51;E;bad verb;x\x07");

    let recorded = actions.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            (
                "find-file".to_string(),
                vec!["src/main.rs:42:7".to_string()]
            ),
            (
                "ediff".to_string(),
                vec!["a;1.txt".to_string(), "b\\2.txt".to_string()]
            ),
        ]
    );
}

#[test]
fn osc633_p_shell_env_updates_and_resets_allowlisted_vars() {
    let session = TerminalSession::with_size(80, 24, 100);
    let updates = Arc::new(Mutex::new(Vec::<rustty::ShellEnv>::new()));
    let cb = Arc::clone(&updates);
    let _obs = session.add_observer(move |ev| {
        if let TerminalEvent::ShellEnvChanged(env) = ev {
            cb.lock().unwrap().push(env);
        }
    });

    session.feed_str("\x1b]633;P;Env=venv:.venv\x07");
    session.feed_str("\x1b]633;P;EnvVar=VIRTUAL_ENV=/proj/.venv\x07");
    session.feed_str("\x1b]633;P;EnvVar=DISALLOWED_SECRET=abc\x07");

    let env = session.shell_env();
    assert_eq!(env.label.as_deref(), Some("venv:.venv"));
    assert_eq!(
        env.vars.get("VIRTUAL_ENV").map(String::as_str),
        Some("/proj/.venv")
    );
    assert!(!env.vars.contains_key("DISALLOWED_SECRET"));

    session.feed_str("\x1b]633;P;EnvReset=1\x07");
    assert!(session.shell_env().is_empty());
    assert!(updates.lock().unwrap().len() >= 3);
}

#[test]
fn osc7_extracts_remote_host_and_windows_paths() {
    let session = TerminalSession::with_size(80, 24, 100);
    session.feed_str("\x1b]7;file://prod-box.example.com/srv/app%20dir\x07");
    assert_eq!(
        session.working_directory_host().as_deref(),
        Some("prod-box.example.com")
    );
    assert_eq!(session.working_directory().as_deref(), Some("/srv/app dir"));

    session.feed_str("\x1b]7;file://WORKSTATION/C:/Users/dev/macros\x07");
    assert_eq!(
        session.working_directory_host().as_deref(),
        Some("WORKSTATION")
    );
    assert_eq!(
        session.working_directory().as_deref(),
        Some("C:/Users/dev/macros")
    );
}

#[test]
fn shell_integration_supports_pwsh_nushell_and_emits_osc133b_and_helpers() {
    assert_eq!(
        ShellIntegration::detect_shell("/usr/local/bin/pwsh"),
        Some(ShellKind::PowerShell)
    );
    assert_eq!(
        ShellIntegration::detect_shell("powershell.exe"),
        Some(ShellKind::PowerShell)
    );
    assert_eq!(
        ShellIntegration::detect_shell("/opt/homebrew/bin/nu"),
        Some(ShellKind::Nushell)
    );
    assert_eq!(
        ShellIntegration::detect_shell("nu.exe"),
        Some(ShellKind::Nushell)
    );

    let tmp = std::env::temp_dir().join(format!("rustty-shell-int-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    for kind in [
        ShellKind::Zsh,
        ShellKind::Bash,
        ShellKind::Fish,
        ShellKind::PowerShell,
        ShellKind::Nushell,
    ] {
        let src = ShellIntegration::script_source(kind);
        assert!(src.contains("133;B"), "{kind:?} script missing OSC 133;B");
        assert!(
            src.contains("51;E;"),
            "{kind:?} script missing OSC 51;E helpers"
        );
        assert!(
            src.contains("633;P;Env"),
            "{kind:?} script missing env reporting"
        );
    }

    let pwsh = ShellIntegration::apply(ShellCommand::new("pwsh"), Some(&tmp));
    assert_eq!(
        pwsh.environment
            .get("RUSTTY_SHELL_INTEGRATION")
            .map(String::as_str),
        Some("1")
    );
    assert!(pwsh.arguments.iter().any(|a| a == "-NoExit"));
    assert!(tmp.join("pwsh/rustty-integration.ps1").is_file());

    let nu = ShellIntegration::apply(ShellCommand::new("nu"), Some(&tmp));
    assert_eq!(
        nu.environment
            .get("RUSTTY_SHELL_INTEGRATION")
            .map(String::as_str),
        Some("1")
    );
    assert!(nu.arguments.iter().any(|a| a == "--execute"));
    assert!(tmp.join("nu/rustty-integration.nu").is_file());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn mode_2027_zwj_flags_vs16_and_combining_cap() {
    let mut term = Terminal::new(20, 4, 10);

    // ZWJ family emoji stays in a single 2-column cell.
    term.feed_str("👨‍👩‍👧‍👦X");
    assert_eq!(term.active_screen().cursor.col, 3);
    let snap = term.snapshot(false);
    let cell = snap.cell(0, 0, false).unwrap();
    assert_eq!(cell.width, 2);
    assert_eq!(cell.text, "👨‍👩‍👧‍👦");
    assert_eq!(snap.cell(2, 0, false).unwrap().text, "X");

    // Regional indicator flag pair combines into a single 2-column cell.
    term.feed_str("\r\n🇺🇸Y");
    assert_eq!(term.active_screen().cursor.col, 3);
    let snap = term.snapshot(false);
    let flag = snap.cell(0, 1, false).unwrap();
    assert_eq!(flag.width, 2);
    assert_eq!(flag.text, "🇺🇸");
    assert_eq!(snap.cell(2, 1, false).unwrap().text, "Y");

    // VS16 upgrades warning sign (⚠ U+26A0) from width 1 to width 2.
    term.feed_str("\r\n⚠\u{FE0F}Z");
    assert_eq!(term.active_screen().cursor.col, 3);
    let snap = term.snapshot(false);
    let warn = snap.cell(0, 2, false).unwrap();
    assert_eq!(warn.width, 2);
    assert_eq!(warn.text, "⚠\u{FE0F}");
    assert_eq!(snap.cell(2, 2, false).unwrap().text, "Z");

    // Combining mark bomb is capped at MAX_GRAPHEME_BYTES without panicking.
    term.feed_str("\r\na");
    for _ in 0..200 {
        term.feed_str("\u{0301}");
    }
    let snap = term.snapshot(false);
    let capped = snap.cell(0, 3, false).unwrap();
    assert!(capped.text.len() <= 64);
}

#[test]
fn dec_special_graphics_charsets_and_shift_controls() {
    let mut term = Terminal::new(20, 4, 10);
    // Designate G0 as DEC Special Graphics and draw a top border.
    term.feed_str("\x1b(0lqqk\x1b(B ok");
    assert_eq!(term.snapshot(false).row_text(0), "┌──┐ ok");

    // G1 + SO/SI switching + DECSC/DECRC preservation (DECRC restores col 1 and G1).
    term.feed_str("\r\n\x1b)0\x0ex\x1b7\x0fA\x1b8\x1b[Cx\x0fB");
    assert_eq!(term.snapshot(false).row_text(1), "│A│B");

    // UK charset maps '#' -> '£', and SS2 shifts a single char from G2.
    term.feed_str("\r\n\x1b*A\x1bN##");
    assert_eq!(term.snapshot(false).row_text(2), "£#");
}

#[test]
fn decsca_selective_erase_and_rectangular_ops() {
    let mut term = Terminal::new(10, 4, 10);
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rcb = Arc::clone(&replies);
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        rcb.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // Write unprotected "AB", protected "CD", unprotected "EF", then selective erase line.
    term.feed_str("AB\x1b[1\"qCD\x1b[2\"qEF\x1b[?2K");
    assert_eq!(term.snapshot(false).row_text(0), "  CD");

    // DECFRA fills a 2x3 rectangle at rows 2..3, cols 2..4 with '#'.
    term.feed_str("\x1b[35;2;2;3;4$x");
    assert_eq!(term.snapshot(false).row_text(1), " ###");
    assert_eq!(term.snapshot(false).row_text(2), " ###");

    // DECCRA copies rows 2..3, cols 2..4 to row 2, col 6.
    term.feed_str("\x1b[2;2;3;4;1;2;6;1$v");
    assert_eq!(term.snapshot(false).row_text(1), " ### ###");
    assert_eq!(term.snapshot(false).row_text(2), " ### ###");

    // DECRQCRA checksum for row 2, cols 2..4 ('#' = 0x23 * 3 = 0x69).
    term.feed_str("\x1b[7;1;2;2;2;4*y");
    // DECERA erases rows 2..3, cols 2..4.
    term.feed_str("\x1b[2;2;3;4$z");
    assert_eq!(term.snapshot(false).row_text(1), "     ###");

    let out = replies.lock().unwrap().join("");
    assert!(
        out.contains("\x1bP7!~0069\x1b\\"),
        "expected DECRQCRA checksum 0069, got {out:?}"
    );
}

#[test]
fn decic_decdc_column_insert_delete_respects_wide_chars() {
    let mut term = Terminal::new(8, 2, 10);
    term.feed_str("A日B\r\nC한D");
    // Cursor at row 1, col 1 -> insert 1 column across both rows.
    term.feed_str("\x1b[1;2H\x1b[1'}");
    assert_eq!(term.snapshot(false).row_text(0), "A 日B");
    assert_eq!(term.snapshot(false).row_text(1), "C 한D");

    // Delete 1 column at col 1 -> restores original alignment.
    term.feed_str("\x1b[1'~");
    assert_eq!(term.snapshot(false).row_text(0), "A日B");
    assert_eq!(term.snapshot(false).row_text(1), "C한D");
}

#[test]
fn decrqm_decrqss_xtgettcap_color_scheme_title_stack_and_modify_other_keys() {
    let mut term = Terminal::new(80, 24, 10);
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rcb = Arc::clone(&replies);
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        rcb.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // ANSI DECRQM (IRM=4) + private DECRQM (2031, 1007).
    term.feed_str("\x1b[4h\x1b[4$p\x1b[?2031h\x1b[?2031$p\x1b[?1007$p");
    // Color scheme DSR (default dark background -> 1).
    term.feed_str("\x1b[?996n");
    // SGR + DECRQSS "m" + DECSCA + DECRQSS "\"q".
    term.feed_str("\x1b[1;3;4:3;38:2::10:20:30m\x1bP$qm\x1b\\\x1b[1\"q\x1bP$q\"q\x1b\\");
    // XTGETTCAP for Smulx (536d756c78) and Su (5375).
    term.feed_str("\x1bP+q5375;536d756c78\x1b\\");

    let joined = replies.lock().unwrap().join("");
    assert!(
        joined.contains("\x1b[4;1$y"),
        "ANSI DECRQM missing: {joined:?}"
    );
    assert!(
        joined.contains("\x1b[?2031;1$y"),
        "2031 DECRQM missing: {joined:?}"
    );
    assert!(
        joined.contains("\x1b[?1007;2$y"),
        "1007 DECRQM missing: {joined:?}"
    );
    assert!(
        joined.contains("\x1b[?997;1n"),
        "996n dark reply missing: {joined:?}"
    );
    assert!(
        joined.contains("\x1bP1$r0;1;3;4:3;38:2::10:20:30m\x1b\\"),
        "DECRQSS m reply mismatch: {joined:?}"
    );
    assert!(
        joined.contains("\x1bP1$r1\"q\x1b\\"),
        "DECRQSS DECSCA reply mismatch: {joined:?}"
    );
    assert!(
        joined.contains("\x1bP1+r5375=31\x1b\\"),
        "XTGETTCAP Su missing: {joined:?}"
    );
    assert!(
        joined.contains("\x1bP1+r536d756c78="),
        "XTGETTCAP Smulx missing: {joined:?}"
    );

    // XTWINOPS 22/23 title stack.
    term.feed_str("\x1b]2;Outer\x07\x1b[22;2t\x1b]2;Inner\x07");
    assert_eq!(term.title, "Inner");
    term.feed_str("\x1b[23;2t");
    assert_eq!(term.title, "Outer");

    // XTMODKEYS (`CSI > 4 ; 2 m`) + InputEncoder fallback.
    term.feed_str("\x1b[>4;2m");
    assert_eq!(term.modes.modify_other_keys, 2);
    let ev = KeyEvent::new(TerminalKey::Enter, KeyModifiers::SHIFT);
    assert_eq!(
        InputEncoder::encode_key(&ev, &term.modes, KittyKeyboardFlags::EMPTY),
        b"\x1b[27;2;13~"
    );
    term.feed_str("\x1b[>4m");
    assert_eq!(term.modes.modify_other_keys, 0);
}

#[test]
fn table_compaction_reclaims_dead_entries_and_preserves_live_cells() {
    let mut term = Terminal::new(20, 4, 4);
    for i in 0..5000 {
        term.feed_str(&format!(
            "\x1b]8;;https://example.com/{i}\x07e\u{0301}\x1b]8;;\x07\r\n"
        ));
    }
    // Live grid + scrollback has at most 8 lines (8 graphemes + 8 links), so automatic GC
    // must keep tables well below the 5000 total entries ever created.
    assert!(
        term.graphemes.len() < 2000,
        "graphemes not compacted: {}",
        term.graphemes.len()
    );
    assert!(
        term.hyperlinks.len() < 2000,
        "hyperlinks not compacted: {}",
        term.hyperlinks.len()
    );
    // Live last row still holds its grapheme and hyperlink intact.
    let snap = term.snapshot(false);
    let last_link_row = snap.rows - 2;
    let cell = snap.cell(0, last_link_row, false).unwrap();
    assert_eq!(cell.text, "e\u{0301}");
    assert!(cell.hyperlink.is_some());
}

#[test]
fn osc99_notifications_chunking_base64_queries_and_reporting() {
    let mut term = Terminal::new(80, 24, 10);
    let shown = Arc::new(Mutex::new(Vec::<rustty::DesktopNotification>::new()));
    let closed = Arc::new(Mutex::new(Vec::<String>::new()));
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));

    let scb = Arc::clone(&shown);
    let ccb = Arc::clone(&closed);
    let rcb = Arc::clone(&replies);
    term.callbacks.on_notification = Some(Box::new(move |n| scb.lock().unwrap().push(n)));
    term.callbacks.on_notification_close = Some(Box::new(move |id| ccb.lock().unwrap().push(id)));
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        rcb.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // 1. Capability query (`p=?`).
    term.feed_str("\x1b]99;i=q1:p=?;\x1b\\");
    assert!(
        replies
            .lock()
            .unwrap()
            .join("")
            .contains("\x1b]99;i=q1:p=?;"),
        "expected OSC 99 capability reply"
    );

    // 2. Multi-chunk notification with base64 body, urgency, occasion, buttons, and report flags.
    let body_b64 = rustty::base64::encode(b"42 tests passed");
    term.feed_str(
        "\x1b]99;i=build-1:d=0:u=2:o=unfocused:a=focus,report:c=1:p=title;Cargo Build\x1b\\",
    );
    term.feed_str(&format!(
        "\x1b]99;i=build-1:d=0:e=1:p=body;{body_b64}\x1b\\"
    ));
    term.feed_str("\x1b]99;i=build-1:d=1:p=buttons;Open\nRetry\x1b\\");

    let list = shown.lock().unwrap().clone();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "build-1");
    assert_eq!(list[0].title, "Cargo Build");
    assert_eq!(list[0].body, "42 tests passed");
    assert_eq!(list[0].urgency, rustty::NotificationUrgency::Critical);
    assert_eq!(list[0].occasion, rustty::NotificationOccasion::Unfocused);
    assert!(list[0].focus_on_activate);
    assert!(list[0].report_on_activate);
    assert!(list[0].report_on_close);
    assert_eq!(list[0].buttons, vec!["Open", "Retry"]);

    // 3. Alive query returns live notification IDs.
    replies.lock().unwrap().clear();
    term.feed_str("\x1b]99;i=a1:p=alive;\x1b\\");
    assert_eq!(
        replies.lock().unwrap().join(""),
        "\x1b]99;i=a1:p=alive;build-1\x1b\\"
    );

    // 4. Activation reply emits 1-based button index back to PTY.
    replies.lock().unwrap().clear();
    term.report_notification_activated("build-1", Some(1));
    assert_eq!(
        replies.lock().unwrap().join(""),
        "\x1b]99;i=build-1;2\x1b\\"
    );

    // 5. Explicit close request (`p=close`) dispatches close callback and removes live ID.
    term.feed_str("\x1b]99;i=build-2:c=1;Finished\x1b\\");
    term.feed_str("\x1b]99;i=build-2:p=close;\x1b\\");
    assert_eq!(closed.lock().unwrap().as_slice(), &["build-2"]);
    assert!(term.notifications.live_ids().is_empty());

    // 6. Host-side close reports `p=close` when `c=1`.
    term.feed_str("\x1b]99;i=build-3:c=1;Alert\x1b\\");
    replies.lock().unwrap().clear();
    term.report_notification_closed("build-3");
    assert_eq!(
        replies.lock().unwrap().join(""),
        "\x1b]99;i=build-3:p=close;\x1b\\"
    );
}

#[test]
fn terminal_new_defaults_to_writeonly_clipboard_and_denies_osc52_read() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Terminal::new inherits the WriteOnly configuration default: writes pass
    // through, read queries (`OSC 52 ; ?`) never reach the host callback.
    let mut term = Terminal::new(80, 24, 10);
    let reads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let r_cb = Arc::clone(&reads);
    let w_cb = Arc::clone(&writes);
    term.callbacks.on_clipboard_request = Some(Box::new(move |_, data| {
        if data.is_none() {
            r_cb.fetch_add(1, Ordering::SeqCst);
        } else {
            w_cb.fetch_add(1, Ordering::SeqCst);
        }
    }));

    let clip_b64 = base64::encode(b"host-clipboard");
    term.feed_str(&format!("\x1b]52;c;{clip_b64}\x07")); // write: allowed
    term.feed_str("\x1b]52;c;?\x07"); // read query: must be denied

    assert_eq!(writes.load(Ordering::SeqCst), 1, "write must reach host");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "read query must be denied");
}

#[test]
fn kitty_graphics_zlib_file_temp_crop_cursor_and_delete_matrix() {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    let mut term = Terminal::new(80, 24, 10);
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rcb = Arc::clone(&replies);
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        rcb.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // 1. zlib compression (`o=z`) + crop (`x,y,w,h`) + sub-cell offset (`X,Y`) + `C=1` no cursor move.
    let raw_rgba = vec![
        10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 1, 2, 3, 255,
    ];
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&raw_rgba).unwrap();
    let compressed = enc.finish().unwrap();
    let b64 = base64::encode(&compressed);

    term.feed_str(&format!(
        "\x1b_Ga=T,f=32,s=2,v=2,o=z,i=10,I=77,p=1,x=1,y=0,w=1,h=2,X=3,Y=4,c=4,r=2,C=1;{b64}\x1b\\"
    ));
    assert_eq!(term.active_screen().cursor.row, 0);
    assert_eq!(term.active_screen().cursor.col, 0);
    let img = term.graphics.images.get(&10).expect("zlib image stored");
    assert_eq!(img.data.as_slice(), raw_rgba.as_slice());
    assert_eq!(img.image_number, 77);
    let pl = &term.graphics.placements[0];
    assert_eq!((pl.src_x, pl.src_y, pl.src_w, pl.src_h), (1, 0, 1, 2));
    assert_eq!((pl.cell_x_offset, pl.cell_y_offset), (3, 4));
    assert!(
        replies
            .lock()
            .unwrap()
            .join("")
            .contains("\x1b_Gi=10,I=77,p=1;OK\x1b\\")
    );

    // 2. Default cursor advance (`C=0`) moves cursor down `r - 1` rows and right `c` cols.
    term.feed_str("\x1b_Ga=p,I=77,p=2,c=5,r=3,z=-5;\x1b\\");
    assert_eq!(term.active_screen().cursor.row, 2);
    assert_eq!(term.active_screen().cursor.col, 5);
    assert_eq!(term.graphics.placements.len(), 2);

    // 3. Delete by z-index (`d=z`) removes only the z=-5 placement.
    term.feed_str("\x1b_Ga=d,d=z,z=-5;\x1b\\");
    assert_eq!(term.graphics.placements.len(), 1);
    assert_eq!(term.graphics.placements[0].placement_id, 1);

    // 4. Local file transfer (`t=f`) with offset `O` and size `S`, plus temp file (`t=t`) auto-unlink.
    // Transfers are opt-in since terminal output is untrusted: enable them explicitly here.
    term.graphics.allow_local_transfers = true;

    let tmp_regular = std::env::temp_dir().join(format!(
        "tty-graphics-protocol-rustty-regular-{}.bin",
        std::process::id()
    ));
    let mut file_bytes = vec![0xAA, 0xBB];
    file_bytes.extend_from_slice(&raw_rgba);
    file_bytes.push(0xCC);
    std::fs::write(&tmp_regular, &file_bytes).unwrap();
    let path_b64 = base64::encode(tmp_regular.to_string_lossy().as_bytes());
    term.feed_str(&format!(
        "\x1b_Ga=t,t=f,f=32,s=2,v=2,O=2,S=16,i=11;{path_b64}\x1b\\"
    ));
    assert_eq!(
        term.graphics.images.get(&11).unwrap().data.as_slice(),
        raw_rgba.as_slice()
    );
    assert!(tmp_regular.exists(), "t=f must not unlink regular file");

    // `t=f` outside the temp area is refused even with transfers enabled.
    let outside = std::env::temp_dir().join(format!("rustty-outside-{}.bin", std::process::id()));
    std::fs::write(&outside, &file_bytes).unwrap();
    let outside_b64 = base64::encode(outside.to_string_lossy().as_bytes());
    replies.lock().unwrap().clear();
    term.feed_str(&format!(
        "\x1b_Ga=t,t=f,f=32,s=2,v=2,i=14;{outside_b64}\x1b\\"
    ));
    assert!(!term.graphics.images.contains_key(&14));
    assert!(replies.lock().unwrap().join("").contains("EACCES"));
    let _ = std::fs::remove_file(&outside);

    let tmp_ephemeral = std::env::temp_dir().join(format!(
        "tty-graphics-protocol-rustty-test-{}.bin",
        std::process::id()
    ));
    std::fs::write(&tmp_ephemeral, &raw_rgba).unwrap();
    let tmp_b64 = base64::encode(tmp_ephemeral.to_string_lossy().as_bytes());
    term.feed_str(&format!("\x1b_Ga=t,t=t,f=32,s=2,v=2,i=12;{tmp_b64}\x1b\\"));
    assert_eq!(
        term.graphics.images.get(&12).unwrap().data.as_slice(),
        raw_rgba.as_slice()
    );
    assert!(
        !tmp_ephemeral.exists(),
        "t=t must unlink temp file containing tty-graphics-protocol"
    );
    let _ = std::fs::remove_file(&tmp_regular);

    // 5. Disabling local file transfers rejects `t=f` with EACCES.
    term.graphics.allow_local_transfers = false;
    replies.lock().unwrap().clear();
    term.feed_str(&format!("\x1b_Ga=t,t=f,f=32,s=2,v=2,i=13;{path_b64}\x1b\\"));
    assert!(!term.graphics.images.contains_key(&13));
    assert!(replies.lock().unwrap().join("").contains("EACCES"));

    // 6. Delete range uppercase (`d=R,x=10,y=12`) frees images 10..=12.
    term.feed_str("\x1b_Ga=d,d=R,x=10,y=12;\x1b\\");
    assert!(term.graphics.images.is_empty());
    assert!(term.graphics.placements.is_empty());
}

#[test]
fn iterm2_osc1337_inline_and_multipart_images_and_dimension_sniffing() {
    // Minimal valid 24-byte PNG header (16x8).
    let mut png_header = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png_header.extend_from_slice(&13u32.to_be_bytes());
    png_header.extend_from_slice(b"IHDR");
    png_header.extend_from_slice(&16u32.to_be_bytes());
    png_header.extend_from_slice(&8u32.to_be_bytes());
    assert_eq!(rustty::sniff_image_dimensions(&png_header), Some((16, 8)));

    // Minimal GIF89a header (32x12).
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&32u16.to_le_bytes());
    gif.extend_from_slice(&12u16.to_le_bytes());
    assert_eq!(rustty::sniff_image_dimensions(&gif), Some((32, 12)));

    let mut term = Terminal::new(80, 24, 10);
    let b64 = base64::encode(&png_header);

    // Non-inline file download (`inline=0`) is ignored.
    term.feed_str(&format!("\x1b]1337;File=inline=0;width=4:{b64}\x07"));
    assert!(term.graphics.placements.is_empty());

    // Inline single-shot transfer with explicit cell size + cursor advance.
    term.feed_str(&format!(
        "\x1b]1337;File=inline=1;width=6;height=2:{b64}\x07"
    ));
    assert_eq!(term.graphics.placements.len(), 1);
    let pl = &term.graphics.placements[0];
    assert_eq!(pl.columns, Some(6));
    assert_eq!(pl.rows, Some(2));
    assert_eq!(term.active_screen().cursor.row, 1);
    assert_eq!(term.active_screen().cursor.col, 6);
    let img = term.graphics.images.get(&pl.image_id).unwrap();
    assert_eq!(img.format, rustty::KittyImageFormat::Encoded);
    assert_eq!((img.pixel_width, img.pixel_height), (16, 8));

    // Multipart chunked transfer with `doNotMoveCursor=1`.
    let mid = b64.len() / 2;
    let row_before = term.active_screen().cursor.row;
    let col_before = term.active_screen().cursor.col;
    term.feed_str("\x1b]1337;MultipartFile=inline=1;width=50%;doNotMoveCursor=1\x07");
    term.feed_str(&format!("\x1b]1337;FilePart={}\x07", &b64[..mid]));
    term.feed_str(&format!("\x1b]1337;FilePart={}\x07", &b64[mid..]));
    term.feed_str("\x1b]1337;FileEnd\x07");
    assert_eq!(term.graphics.placements.len(), 2);
    assert_eq!(term.graphics.placements[1].columns, Some(40));
    assert_eq!(term.active_screen().cursor.row, row_before);
    assert_eq!(term.active_screen().cursor.col, col_before);
}

#[test]
fn simd_parser_bulk_matches_byte_by_byte_across_ascii_utf8_and_strings() {
    let mut stream = Vec::new();
    // Long printable ASCII runs (> 64 bytes to exercise AVX2/NEON/SSE2 loops + tails).
    stream.extend_from_slice(
        b"The quick brown fox jumps over the lazy dog 0123456789 !@#$%^&*()_+-=[]{}|;:',.<>?/\r\n",
    );
    // Mixed UTF-8 (CJK, emoji, ZWJ, flags, combining marks) + invalid UTF-8 bytes.
    stream.extend_from_slice("Hello 世界 🚀 👨‍👩‍👧‍👦 🇺🇸 café ".as_bytes());
    stream.extend_from_slice(&[0xFF, 0xFE, 0xC0, 0xAF, 0xE2, 0x28, 0xA1]);
    stream.extend_from_slice(b"\r\n");
    // Large OSC title + OSC 8 hyperlink + CAN-aborted OSC + large Kitty Graphics APC payload.
    stream.extend_from_slice(b"\x1b]2;SIMD Parser Verification Title 0123456789abcdef\x07");
    stream.extend_from_slice(b"\x1b]2;Aborted\x18VisibleAfterCan\r\n");
    stream.extend_from_slice(
        b"\x1b]8;id=simd;https://example.com/path/to/simd/test\x1b\\Link\x1b]8;;\x1b\\\r\n",
    );
    let big_pixels = vec![42u8; 4096];
    let big_b64 = base64::encode(&big_pixels);
    stream.extend_from_slice(format!("\x1b_Ga=t,f=32,s=32,v=32,i=99;{big_b64}\x1b\\").as_bytes());
    // Dense CSI SGR & cursor movement.
    for i in 0..30 {
        stream.extend_from_slice(
            format!(
                "\x1b[38;5;{}mLine-{i:02} 日本語テスト\x1b[0m\r\n",
                (i * 7) % 256
            )
            .as_bytes(),
        );
    }

    let mut bulk = Terminal::new(40, 12, 100);
    bulk.feed(&stream);

    for chunk_size in [1usize, 3, 7, 17, 33] {
        let mut chunked = Terminal::new(40, 12, 100);
        for chunk in stream.chunks(chunk_size) {
            chunked.feed(chunk);
        }
        assert_eq!(
            bulk.modes, chunked.modes,
            "modes mismatch chunk={chunk_size}"
        );
        assert_eq!(
            bulk.active_screen().cursor,
            chunked.active_screen().cursor,
            "cursor mismatch chunk={chunk_size}"
        );
        assert_eq!(
            bulk.visible_text_hash(),
            chunked.visible_text_hash(),
            "hash mismatch chunk={chunk_size}"
        );
        assert_eq!(
            bulk.title, chunked.title,
            "title mismatch chunk={chunk_size}"
        );
        assert_eq!(
            bulk.graphics.images.get(&99).map(|i| i.data.as_slice()),
            chunked.graphics.images.get(&99).map(|i| i.data.as_slice()),
            "graphics payload mismatch chunk={chunk_size}"
        );
        assert_eq!(
            bulk.full_text(),
            chunked.full_text(),
            "full_text mismatch chunk={chunk_size}"
        );
    }
}

#[test]
fn sixel_dcs_decodes_rgb_hls_rle_transparency_and_xtsmgraphics() {
    let mut term = Terminal::new(80, 24, 10);
    let replies = Arc::new(Mutex::new(Vec::<String>::new()));
    let rcb = Arc::clone(&replies);
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        rcb.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // Query XTSMGRAPHICS color registers (Pi=1, Pa=1) and geometry (Pi=2, Pa=1) + DA1.
    term.feed_str("\x1b[?1;1;0S\x1b[?2;1;0S\x1b[c");
    let out = replies.lock().unwrap().join("");
    assert!(
        out.contains("\x1b[?1;0;1024S"),
        "color registers reply missing: {out:?}"
    );
    assert!(
        out.contains("\x1b[?2;0;"),
        "geometry reply missing: {out:?}"
    );
    assert!(
        out.contains("\x1b[?62;4;22c"),
        "DA1 should advertise Sixel (4): {out:?}"
    );

    // Transparent Sixel (P2=1): 4x12 image using RGB (#1;2;100;0;0 = red), RLE (!4~ = 4x6 solid),
    // graphics newline (-), and HLS (#2;1;240;50;100 = green), single band of bottom pixel ('_').
    term.feed_str("\x1bP0;1;0q\"1;1;4;12#1;2;100;0;0!4~-#2;1;240;50;100!4_\x1b\\");
    assert_eq!(term.graphics.placements.len(), 1);
    let pl = &term.graphics.placements[0];
    let img = term
        .graphics
        .images
        .get(&pl.image_id)
        .expect("sixel stored");
    assert_eq!(img.format, rustty::KittyImageFormat::Rgba32);
    assert_eq!((img.pixel_width, img.pixel_height), (4, 12));
    assert_eq!(img.data.len(), 4 * 12 * 4);
    // Top-left pixel (0, 0) is red opaque (255, 0, 0, 255).
    assert_eq!(&img.data[0..4], &[255, 0, 0, 255]);
    // Pixel (0, 6) in second band had bit 0 unset (`_` = 0x5F - 0x3F = 0x20 = bit 5 only) -> transparent!
    let px_0_6 = (6 * 4) * 4;
    assert_eq!(&img.data[px_0_6..px_0_6 + 4], &[0, 0, 0, 0]);
    // Pixel (0, 11) in second band has bit 5 set -> HLS(240°, 50%, 100%) = pure green (0, 255, 0, 255).
    let px_0_11 = (11 * 4) * 4;
    assert_eq!(&img.data[px_0_11..px_0_11 + 4], &[0, 255, 0, 255]);

    // Cursor advanced below the Sixel image (row >= 1, col == 0).
    assert!(term.active_screen().cursor.row >= 1);
    assert_eq!(term.active_screen().cursor.col, 0);

    // DECSET 1070l shares color registers across consecutive Sixel graphics.
    term.feed_str("\x1b[?1070l\x1bP0;1;0q#5;2;0;0;100~\x1b\\\x1bP0;1;0q#5~\x1b\\");
    assert_eq!(term.graphics.placements.len(), 3);
    let shared_img = term
        .graphics
        .images
        .get(&term.graphics.placements[2].image_id)
        .unwrap();
    assert_eq!(&shared_img.data[0..4], &[0, 0, 255, 255]);
}

#[test]
fn kitty_unicode_placeholders_resolve_virtual_placements_and_diacritics() {
    let mut term = Terminal::new(20, 6, 10);
    // Upload 4x4 RGBA image (id=0x010203 = 66051) with a virtual 2x2 cell placement (U=1, p=5).
    let pixels = vec![255u8; 4 * 4 * 4];
    let b64 = base64::encode(&pixels);
    term.feed_str(&format!(
        "\x1b_Ga=T,U=1,f=32,s=4,v=4,i=66051,p=5,c=2,r=2;{b64}\x1b\\"
    ));
    // Virtual placement must NOT move the cursor.
    assert_eq!(
        (
            term.active_screen().cursor.row,
            term.active_screen().cursor.col
        ),
        (0, 0)
    );
    assert!(term.graphics.placements[0].is_virtual);

    let d0 = rustty::index_to_diacritic(0).unwrap();
    let d1 = rustty::index_to_diacritic(1).unwrap();
    let ph = rustty::KITTY_PLACEHOLDER_CHAR;

    // Paint a 2x2 placeholder grid at row 1, col 2 using fg RGB=(1,2,3) for image_id=66051
    // and underline color palette 5 for placement_id=5; second cell on each row uses implicit col+1.
    term.feed_str(&format!(
        "\x1b[2;3H\x1b[38;2;1;2;3;58;5;5m{ph}{d0}{d0}{ph}\x1b[3;3H{ph}{d1}{d0}{ph}\x1b[0m"
    ));

    let snap = term.snapshot(false);
    let runs = snap.resolve_unicode_placeholders();
    assert_eq!(runs.len(), 2, "expected 2 horizontal placeholder slices");
    assert_eq!(runs[0].image_id, 66051);
    assert_eq!(runs[0].placement_id, 5);
    assert_eq!((runs[0].viewport_row, runs[0].viewport_col), (1, 2));
    assert_eq!((runs[0].columns, runs[0].rows), (2, 1));
    assert_eq!(
        (runs[0].src_x, runs[0].src_y, runs[0].src_w, runs[0].src_h),
        (0, 0, 4, 2)
    );

    assert_eq!((runs[1].viewport_row, runs[1].viewport_col), (2, 2));
    assert_eq!(
        (runs[1].src_x, runs[1].src_y, runs[1].src_w, runs[1].src_h),
        (0, 2, 4, 2)
    );
}

#[test]
fn kitty_animations_transmit_compose_control_tick_and_delete_frames() {
    let mut term = Terminal::new(40, 10, 10);
    // Root frame 1: 2x2 solid red RGBA.
    let red_2x2 = vec![
        255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
    ];
    let red_b64 = base64::encode(&red_2x2);
    term.feed_str(&format!("\x1b_Ga=T,f=32,s=2,v=2,i=20,C=1;{red_b64}\x1b\\"));

    // Frame 2 (`a=f`): base on frame 1 (`c=1`), draw a 1x1 green pixel at (1, 0) with gap=50ms (`z=50`).
    let green_1x1 = base64::encode(&[0, 255, 0, 255]);
    term.feed_str(&format!(
        "\x1b_Ga=f,f=32,i=20,c=1,s=1,v=1,x=1,y=0,z=50;{green_1x1}\x1b\\"
    ));

    // Compose (`a=c`): copy pixel (1,0) from frame 2 (`r=2`) onto frame 2 (`c=2`) at (0,1).
    term.feed_str("\x1b_Ga=c,i=20,r=2,c=2,x=1,y=0,w=1,h=1,X=0,Y=1,C=1;\x1b\\");

    let img = term.graphics.images.get(&20).unwrap();
    assert_eq!(img.total_frames(), 2);
    // Frame 2 pixel (0,0) inherited red from frame 1; (1,0) and (0,1) are green!
    let f2 = &img.frames[0].data;
    assert_eq!(&f2[0..4], &[255, 0, 0, 255]);
    assert_eq!(&f2[4..8], &[0, 255, 0, 255]);
    assert_eq!(&f2[8..12], &[0, 255, 0, 255]);

    // Set root frame gap to 30ms, loop_limit=2 (1 full loop then stop), and start running (`s=3`).
    term.feed_str("\x1b_Ga=a,i=20,r=1,z=30,v=2,s=3;\x1b\\");
    assert_eq!(term.next_animation_delay_ms(), Some(30));

    // Tick 30ms -> advances to frame 2 (index 1).
    assert!(term.tick_animations(30));
    assert_eq!(term.graphics.images.get(&20).unwrap().current_frame, 1);
    assert_eq!(term.next_animation_delay_ms(), Some(50));

    // Tick 50ms -> finishes loop 1 (`loop_limit == 2` means 1 loop), stops animation!
    assert!(!term.tick_animations(50));
    assert_eq!(
        term.graphics.images.get(&20).unwrap().animation_state,
        rustty::KittyAnimationState::Stopped
    );
    assert_eq!(term.next_animation_delay_ms(), None);

    // Delete extra animation frames (`d=f`).
    term.feed_str("\x1b_Ga=d,d=f,i=20;\x1b\\");
    assert_eq!(term.graphics.images.get(&20).unwrap().total_frames(), 1);
}

#[test]
fn decdwl_decdhl_decswl_line_sizes_wrapping_clamping_and_resize() {
    let mut term = Terminal::new(10, 6, 20);
    // Row 0: double-width (`ESC # 6`), effective width = 5 cols.
    term.feed_str("\x1b#6ABCDEF");
    assert_eq!(
        term.primary_screen.lines[0].line_size,
        rustty::LineSize::DoubleWidth
    );
    assert_eq!(term.primary_screen.lines[0].effective_cols(), 5);
    assert_eq!(term.row_plain_text(&term.primary_screen.lines[0]), "ABCDE");
    // Wrapped onto row 1 as normal single-width line.
    assert_eq!(
        term.primary_screen.lines[1].line_size,
        rustty::LineSize::Single
    );
    assert_eq!(term.row_plain_text(&term.primary_screen.lines[1]), "F");

    // Rows 2 & 3: double-height top (`ESC # 3`) and bottom (`ESC # 4`).
    term.feed_str("\x1b[3;1H\x1b#3BIG\x1b[4;1H\x1b#4BIG");
    assert_eq!(
        term.primary_screen.lines[2].line_size,
        rustty::LineSize::DoubleHeightTop
    );
    assert_eq!(
        term.primary_screen.lines[3].line_size,
        rustty::LineSize::DoubleHeightBottom
    );

    // Switching a populated line from Single to DoubleWidth truncates cells past cols/2 and clamps cursor.
    term.feed_str("\x1b[5;1H012345678\x1b#6");
    assert_eq!(
        term.primary_screen.lines[4].line_size,
        rustty::LineSize::DoubleWidth
    );
    assert_eq!(term.row_plain_text(&term.primary_screen.lines[4]), "01234");
    assert_eq!(term.primary_screen.cursor.col, 4);

    // Resize preserves DoubleHeightTop/Bottom attributes without soft-wrap merging.
    term.resize(12, 6, 0, 0);
    assert_eq!(
        term.primary_screen.lines[2].line_size,
        rustty::LineSize::DoubleHeightTop
    );
    assert_eq!(
        term.primary_screen.lines[3].line_size,
        rustty::LineSize::DoubleHeightBottom
    );

    // ESC # 5 resets back to Single; ED 2 clears line_size back to Single.
    term.feed_str("\x1b[3;1H\x1b#5");
    assert_eq!(
        term.primary_screen.lines[2].line_size,
        rustty::LineSize::Single
    );
    term.feed_str("\x1b[2J");
    assert_eq!(
        term.primary_screen.lines[0].line_size,
        rustty::LineSize::Single
    );
    assert_eq!(
        term.primary_screen.lines[3].line_size,
        rustty::LineSize::Single
    );
}

#[test]
fn osc66_text_sizing_params_grid_reservation_snapshot_and_gc() {
    // Parameter parser checks.
    let p = rustty::Osc66Params::parse("s=2:w=3:n=1:d=2:v=2:h=1").unwrap();
    assert_eq!(p.scale, 2);
    assert_eq!(p.width, 3);
    assert_eq!(p.frac_num, 1);
    assert_eq!(p.frac_den, 2);
    assert_eq!(p.v_align, 2);
    assert_eq!(p.h_align, 1);
    assert!((p.font_scale() - 1.0).abs() < 1e-5);
    assert!(rustty::Osc66Params::parse("s=0").is_none());
    assert!(rustty::Osc66Params::parse("s=8").is_none());
    assert!(rustty::Osc66Params::parse("n=3:d=2").is_none());
    assert!(rustty::Osc66Params::parse("v=3").is_none());
    assert!(rustty::Osc66Params::parse("h=3").is_none());

    let mut term = Terminal::new(20, 8, 10);
    // Write 2x scaled text "Hi" (auto width 2 -> 4x2 cell box).
    term.feed_str("\x1b]66;s=2:v=2:h=2;Hi\x1b\\");
    assert_eq!(term.primary_screen.cursor.row, 0);
    assert_eq!(term.primary_screen.cursor.col, 4);

    let lead = term.primary_screen.lines[0].cells[0];
    assert!(lead.is_scaled_lead());
    let run = term.scaled_runs.get(lead.codepoint).unwrap();
    assert_eq!(run.text, "Hi");
    assert_eq!(run.scale, 2);
    assert_eq!((run.span_cols, run.span_rows), (4, 2));
    assert_eq!((run.v_align, run.h_align), (2, 2));

    // Remaining cells in 2x4 rectangle are SCALED_SPACER.
    assert!(term.primary_screen.lines[0].cells[1].is_scaled_spacer());
    assert!(term.primary_screen.lines[0].cells[3].is_scaled_spacer());
    assert!(term.primary_screen.lines[1].cells[0].is_scaled_spacer());
    assert!(term.primary_screen.lines[1].cells[3].is_scaled_spacer());
    assert!(!term.primary_screen.lines[0].cells[4].is_scaled_spacer());

    // Side-by-side OSC 66 text with fractional scale (`s=2:n=3:d=4` -> 1.5x).
    term.feed_str("\x1b]66;s=2:n=3:d=4:w=2;!\x1b\\");
    let lead2 = term.primary_screen.lines[0].cells[4];
    assert!(lead2.is_scaled_lead());
    let run2 = term.scaled_runs.get(lead2.codepoint).unwrap();
    assert_eq!(run2.text, "!");
    assert!((run2.font_scale() - 1.5).abs() < 1e-5);
    assert_eq!((run2.span_cols, run2.span_rows), (4, 2));

    // Snapshot row_text resolves SCALED_LEAD and skips SCALED_SPACER.
    let snap = term.snapshot(false);
    assert_eq!(snap.row_text(0), "Hi!");
    assert_eq!(snap.row_text(1), "");

    // Overwrite first scaled text and run compact_tables(): dead entry reclaimed, live remapped.
    term.feed_str("\x1b[1;1HXXXX");
    let before = term.scaled_runs.len();
    term.compact_tables();
    assert!(term.scaled_runs.len() < before);
    let remapped = term.primary_screen.lines[0].cells[4];
    assert!(remapped.is_scaled_lead());
    assert_eq!(term.scaled_runs.get(remapped.codepoint).unwrap().text, "!");
}

#[test]
fn modes_1007_1016_2031_and_kitty_keyboard_completeness() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);
    let mut term = Terminal::new(80, 24, 1000);
    term.callbacks.on_response_bytes = Some(Box::new(move |b| {
        r.lock()
            .unwrap()
            .push(String::from_utf8_lossy(&b).into_owned());
    }));

    // 1. Mode 1016 SGR-pixel mouse encoding emits 1-based pixel coordinates.
    term.feed_str("\x1b[?1000h\x1b[?1016h");
    assert!(term.modes.sgr_pixel_mouse);
    let px_press = InputEncoder::encode_mouse_with_pixels(
        MouseButton::Left,
        MouseEventKind::Press,
        4,
        2,
        Some(123),
        Some(45),
        KeyModifiers::CONTROL,
        &term.modes,
    );
    assert_eq!(String::from_utf8(px_press).unwrap(), "\x1b[<16;124;46M");
    let px_release = InputEncoder::encode_mouse_with_pixels(
        MouseButton::Left,
        MouseEventKind::Release,
        4,
        2,
        Some(123),
        Some(45),
        KeyModifiers::EMPTY,
        &term.modes,
    );
    assert_eq!(String::from_utf8(px_release).unwrap(), "\x1b[<0;124;46m");
    term.feed_str("\x1b[?1000l\x1b[?1016l");

    // 2. Mode 1007 alternate scroll translates wheel on alt screen when mouse tracking is off.
    term.feed_str("\x1b[?1049h\x1b[?1007h");
    assert_eq!(
        InputEncoder::encode_alternate_scroll(2, &term.modes),
        b"\x1b[A\x1b[A"
    );
    term.feed_str("\x1b[?1h"); // DECCKM application cursor keys
    assert_eq!(
        InputEncoder::encode_alternate_scroll(-1, &term.modes),
        b"\x1bOB"
    );
    // Disabled when mouse tracking is active or on primary screen.
    term.feed_str("\x1b[?1000h");
    assert!(InputEncoder::encode_alternate_scroll(1, &term.modes).is_empty());
    term.feed_str("\x1b[?1000l\x1b[?1049l");
    assert!(InputEncoder::encode_alternate_scroll(1, &term.modes).is_empty());

    // 3. Mode 2031 dark/light color scheme notifications and CSI ? 996 n query.
    term.feed_str("\x1b[?2031h");
    term.set_color_scheme(false);
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?997;2n");
    // Repeated identical scheme does not re-emit.
    let count_before = responses.lock().unwrap().len();
    term.set_color_scheme(false);
    assert_eq!(responses.lock().unwrap().len(), count_before);
    // Explicit query reflects the host-reported light scheme.
    term.feed_str("\x1b[?996n");
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?997;2n");
    // Switching back to dark emits CSI ? 997 ; 1 n.
    term.set_color_scheme(true);
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?997;1n");

    // 4. Kitty Keyboard Protocol: REPORT_ALTERNATE_KEYS, functional keys with events, F13..F35.
    let flags = KittyKeyboardFlags::DISAMBIGUATE
        .union(KittyKeyboardFlags::REPORT_EVENT_TYPES)
        .union(KittyKeyboardFlags::REPORT_ALTERNATE_KEYS)
        .union(KittyKeyboardFlags::REPORT_ALL_KEYS);

    // Shift+Ctrl+a with shifted_key='A' and base_layout_key='q' -> 97:65:113
    let alt_ev = KeyEvent::new(
        TerminalKey::Char('a'),
        KeyModifiers::SHIFT.union(KeyModifiers::CONTROL),
    )
    .with_shifted_key('A')
    .with_base_layout_key('q');
    assert_eq!(
        String::from_utf8(InputEncoder::encode_key(&alt_ev, &term.modes, flags)).unwrap(),
        "\x1b[97:65:113;6u"
    );

    // Functional keys with REPORT_EVENT_TYPES (release & repeat) + F3 CSI 13 ~ rule.
    let up_release =
        KeyEvent::new(TerminalKey::Up, KeyModifiers::EMPTY).with_event_type(KeyEventType::Release);
    assert_eq!(
        String::from_utf8(InputEncoder::encode_key(&up_release, &term.modes, flags)).unwrap(),
        "\x1b[1;1:3A"
    );
    let f3_shift =
        KeyEvent::new(TerminalKey::F(3), KeyModifiers::SHIFT).with_event_type(KeyEventType::Repeat);
    assert_eq!(
        String::from_utf8(InputEncoder::encode_key(&f3_shift, &term.modes, flags)).unwrap(),
        "\x1b[13;2:2~"
    );
    let f13 = KeyEvent::new(TerminalKey::F(13), KeyModifiers::EMPTY);
    assert_eq!(
        String::from_utf8(InputEncoder::encode_key(&f13, &term.modes, flags)).unwrap(),
        "\x1b[57376u"
    );
    let caps_a = KeyEvent::new(TerminalKey::Char('a'), KeyModifiers::CAPS_LOCK);
    assert_eq!(
        String::from_utf8(InputEncoder::encode_key(&caps_a, &term.modes, flags)).unwrap(),
        "\x1b[97;65u"
    );
}
