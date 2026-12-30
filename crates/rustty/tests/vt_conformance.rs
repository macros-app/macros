//! VT500 / xterm / Ghostty conformance regression tests and throughput smoke checks.

use std::sync::{Arc, Mutex};

use rustty::{
    AttentionRequest, BidiDirection, ClipboardLocation, ClipboardPolicy, DesktopNotification,
    InputEncoder, KeyEvent, KeyEventType, KeyModifiers, KittyKeyboardFlags, LineSize, MouseButton,
    MouseEncoding, MouseEventKind, MouseTrackingMode, NotificationOccasion, PointerShape,
    ProgressState, PromptKind, RichClipboardRequest, StyleFlags, Terminal, TerminalCallbacks,
    TerminalConfiguration, TerminalKey, TerminalModes, TerminalRgb, UnderlineStyle,
    XTERM_RUSTTY_TERMINFO,
};

#[test]
fn osc9_and_osc777_notifications_disambiguate_from_progress_and_support_win32_mode_9001() {
    let notifs = Arc::new(Mutex::new(Vec::<DesktopNotification>::new()));
    let n = Arc::clone(&notifs);
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);

    let mut term = Terminal::new(80, 24, 100);
    term.callbacks = TerminalCallbacks {
        on_notification: Some(Box::new(move |d| n.lock().unwrap().push(d))),
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        ..Default::default()
    };

    // OSC 9;4 updates progress only (must not fire a desktop notification).
    term.feed_str("\x1b]9;4;1;50\x07");
    assert_eq!(term.progress, ProgressState::Normal(50));
    assert!(notifs.lock().unwrap().is_empty());

    // ConEmu / Windows Terminal OSC 9 subcommands (CWD `9;9;...`, tab title `9;3;...`,
    // sleep `9;1;...`, wait-for-input `9;5` / `9;12`, etc.) must not leak as notifications.
    term.feed_str("\x1b]9;9;/Users/kyle/repos/macros\x07");
    term.feed_str("\x1b]9;9;C:\\Users\\kyle\x1b\\");
    term.feed_str("\x1b]9;3;Tab Title\x07");
    term.feed_str("\x1b]9;1;100\x07");
    term.feed_str("\x1b]9;5\x07");
    term.feed_str("\x1b]9;12\x07");
    assert!(
        notifs.lock().unwrap().is_empty(),
        "ConEmu OSC 9 subcommands must not fire desktop notifications"
    );

    // Plain OSC 9;<msg> fires an unfocused DesktopNotification without altering progress.
    term.feed_str("\x1b]9;Build complete\x07");
    term.feed_str("\x1b]9;42 tests passed\x07");
    assert_eq!(term.progress, ProgressState::Normal(50));
    {
        let list = notifs.lock().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "");
        assert_eq!(list[0].body, "Build complete");
        assert_eq!(list[0].occasion, NotificationOccasion::Unfocused);
        assert_eq!(list[1].body, "42 tests passed");
    }

    // OSC 777;notify;<title>;<body> fires a titled unfocused DesktopNotification.
    term.feed_str("\x1b]777;notify;Tests;All 42 passed\x1b\\");
    {
        let list = notifs.lock().unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[2].title, "Tests");
        assert_eq!(list[2].body, "All 42 passed");
        assert_eq!(list[2].occasion, NotificationOccasion::Unfocused);
    }

    // DECSET 9001 (Win32 Input Mode) toggles and responds accurately in DECRQM.
    term.feed_str("\x1b[?9001h\x1b[?9001$p");
    assert!(term.modes.win32_input_mode);
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?9001;1$y");
    term.feed_str("\x1b[?9001l\x1b[?9001$p");
    assert!(!term.modes.win32_input_mode);
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[?9001;2$y");
}

#[test]
fn vt_conformance_declrmm_margins_with_scroll_insert_delete_and_rect_ops() {
    let mut term = Terminal::new(12, 6, 100);
    // Fill 6 rows with visible 12-char pattern so margin preservation is obvious.
    for r in 0..6 {
        let ch = (b'A' + r as u8) as char;
        term.feed_str(&format!("\x1b[{};1H{}", r + 1, ch.to_string().repeat(12)));
    }

    // Enable left/right margins (cols 3..10, 1-based) and top/bottom margins (rows 2..5, 1-based).
    term.feed_str("\x1b[?69h\x1b[3;10s\x1b[2;5r");
    // Scroll up 1 line inside the box (rows 2..5, cols 3..10 only).
    term.feed_str("\x1b[1S");

    let snap = term.snapshot(false);
    // Row 0 (outside top margin) completely untouched.
    assert_eq!(snap.row_text(0), "AAAAAAAAAAAA");
    // Row 1 (inside top margin): left/right borders stay 'B', interior scrolled from 'C'.
    assert_eq!(snap.row_text(1), "BBCCCCCCCCBB");
    assert_eq!(snap.row_text(2), "CCDDDDDDDDCC");
    assert_eq!(snap.row_text(3), "DDEEEEEEEEDD");
    // Row 4 (bottom of scroll box): interior cleared to spaces, borders stay 'E'.
    assert_eq!(snap.row_text(4), "EE        EE");
    // Row 5 (outside bottom margin) untouched.
    assert_eq!(snap.row_text(5), "FFFFFFFFFFFF");

    // DECFRA fills a sub-rectangle inside cols 4..9, rows 2..4 with '#'.
    term.feed_str("\x1b[35;2;4;4;9$x");
    let snap2 = term.snapshot(false);
    assert_eq!(snap2.row_text(1), "BBC######CBB");
    assert_eq!(snap2.row_text(2), "CCD######DCC");
    assert_eq!(snap2.row_text(3), "DDE######EDD");
}

#[test]
fn vt_conformance_decdwl_decdhl_with_wide_chars_and_alt_screen_decsc() {
    let mut term = Terminal::new(10, 4, 100);
    // Write a double-width line (`DECDWL`: effective cols = 5) containing CJK + ASCII.
    term.feed_str("\x1b#6日AB");
    assert_eq!(
        term.primary_screen.lines[0].line_size,
        LineSize::DoubleWidth
    );
    assert_eq!(term.primary_screen.lines[0].effective_cols(), 5);
    assert_eq!(term.primary_screen.cursor.col, 4);

    // Save cursor + SGR bold + DEC Special Graphics charset, enter alt screen, mutate, exit.
    term.feed_str("\x1b[1m\x1b(0\x1b7");
    term.feed_str("\x1b[?1049h\x1b[0m\x1b(BALT");
    assert!(term.modes.alternate_screen);
    assert_eq!(term.snapshot(false).row_text(0), "ALT");

    // Leave alt screen and restore cursor via DECRC (`ESC 8`).
    term.feed_str("\x1b[?1049l\x1b8q");
    assert!(!term.modes.alternate_screen);
    // 'q' under DEC Special Graphics maps to horizontal box-drawing line '─' at col 4.
    assert_eq!(term.snapshot(false).row_text(0), "日AB─");
}

#[test]
fn vt_conformance_wide_char_split_repair_across_ich_dch_ech() {
    let mut term = Terminal::new(10, 3, 100);
    // "日本語" occupies cols 0..6: [日][_][本][_][語][_]
    term.feed_str("日本語");
    // Overwrite trailing spacer of '本' (col 3, 1-based col 4) with 'X' -> '本' lead must clear.
    term.feed_str("\x1b[1;4HX");
    let snap = term.snapshot(false);
    assert_eq!(snap.row_text(0), "日 X語");

    // ECH on col 4 (lead of '語') must clear both lead and spacer without leaving orphan spacers.
    term.feed_str("\x1b[1;5H\x1b[1X");
    let row = &term.primary_screen.lines[0];
    assert!(!row.cells[4].is_wide());
    assert!(!row.cells[5].is_wide_spacer());
}

#[test]
fn throughput_smoke_ascii_sgr_and_utf8_stream_integrity() {
    let mut term = Terminal::new(120, 40, 2_000);
    let mut payload = String::with_capacity(512 * 1024);
    for i in 0..4_000 {
        payload.push_str(&format!(
            "\x1b[38;2;{};{};{}mline-{i:04}: 日本語 🚀 https://example.com/{i}\x1b[0m\r\n",
            (i * 3) % 256,
            (i * 7) % 256,
            (i * 11) % 256
        ));
    }
    // Feed in irregular chunks (mirroring real PTY reads) and verify tail integrity.
    let bytes = payload.as_bytes();
    let mut pos = 0;
    let mut step = 17usize;
    while pos < bytes.len() {
        let end = (pos + step).min(bytes.len());
        term.feed(&bytes[pos..end]);
        pos = end;
        step = (step * 3) % 4093 + 13;
    }
    let snap = term.snapshot(false);
    let visible = snap.visible_text();
    assert!(
        visible.contains("line-3999: 日本語 🚀 https://example.com/3999"),
        "expected final line in viewport, got:\n{visible}"
    );
    assert_eq!(term.primary_screen.scrollback.len(), 2_000);
}

#[test]
fn win32_input_mode_deckpam_kitty_pua_and_extended_mouse_buttons() {
    // 1. Win32 Input Mode (Mode 9001) encodes press and release with VK, UC, Kd, Cs.
    let modes = TerminalModes {
        win32_input_mode: true,
        ..TerminalModes::default()
    };
    let press_a = KeyEvent::new(TerminalKey::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(
        InputEncoder::encode_key(&press_a, &modes, KittyKeyboardFlags::EMPTY),
        b"\x1b[65;0;1;1;8;1_"
    );
    let release_up =
        KeyEvent::new(TerminalKey::Up, KeyModifiers::SHIFT).with_event_type(KeyEventType::Release);
    assert_eq!(
        InputEncoder::encode_key(&release_up, &modes, KittyKeyboardFlags::EMPTY),
        b"\x1b[38;0;0;0;272;1_"
    );

    // 2. DECKPAM vs DECKPNM keypad encoding.
    let mut kp_modes = TerminalModes::default();
    assert_eq!(
        InputEncoder::encode_key(
            &KeyEvent::new(TerminalKey::KpDigit(5), KeyModifiers::EMPTY),
            &kp_modes,
            KittyKeyboardFlags::EMPTY,
        ),
        b"5"
    );
    kp_modes.application_keypad = true;
    assert_eq!(
        InputEncoder::encode_key(
            &KeyEvent::new(TerminalKey::KpDigit(5), KeyModifiers::EMPTY),
            &kp_modes,
            KittyKeyboardFlags::EMPTY,
        ),
        b"\x1bOu"
    );
    assert_eq!(
        InputEncoder::encode_key(
            &KeyEvent::new(TerminalKey::KpEnter, KeyModifiers::EMPTY),
            &kp_modes,
            KittyKeyboardFlags::EMPTY,
        ),
        b"\x1bOM"
    );

    // 3. Kitty functional / modifier / media keys under REPORT_ALL_KEYS.
    let all_flags =
        KittyKeyboardFlags::REPORT_ALL_KEYS.union(KittyKeyboardFlags::REPORT_EVENT_TYPES);
    let lshift_rel = KeyEvent::new(TerminalKey::LeftShift, KeyModifiers::SHIFT)
        .with_event_type(KeyEventType::Release);
    assert_eq!(
        InputEncoder::encode_key(&lshift_rel, &TerminalModes::default(), all_flags),
        b"\x1b[57441;2:3u"
    );
    let media_play = KeyEvent::new(TerminalKey::MediaPlay, KeyModifiers::EMPTY);
    assert_eq!(
        InputEncoder::encode_key(
            &media_play,
            &TerminalModes::default(),
            KittyKeyboardFlags::DISAMBIGUATE
        ),
        b"\x1b[57428u"
    );

    // 4. Horizontal wheel & extra mouse buttons (Back/Forward) in SGR 1006.
    let mouse_modes = TerminalModes {
        mouse_tracking: MouseTrackingMode::Normal,
        mouse_encoding: MouseEncoding::Sgr,
        ..TerminalModes::default()
    };
    assert_eq!(
        InputEncoder::encode_mouse(
            MouseButton::WheelLeft,
            MouseEventKind::Press,
            4,
            2,
            KeyModifiers::EMPTY,
            &mouse_modes,
        ),
        b"\x1b[<66;5;3M"
    );
    assert_eq!(
        InputEncoder::encode_mouse(
            MouseButton::Forward,
            MouseEventKind::Press,
            0,
            0,
            KeyModifiers::EMPTY,
            &mouse_modes,
        ),
        b"\x1b[<129;1;1M"
    );
}

#[test]
fn deccara_decrara_and_xtqmodkeys_respect_decsace() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);

    let mut term = Terminal::new(8, 4, 100);
    term.callbacks = TerminalCallbacks {
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        ..Default::default()
    };

    // XTQMODKEYS (`CSI ? 4 m`) reports active modifyOtherKeys level.
    term.feed_str("\x1b[>4;2m\x1b[?4m");
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[>4;2m");

    // Fill 4x8 grid and enable rectangular attribute extent (`DECSACE` `CSI 2 * x`).
    for row in 1..=4 {
        term.feed_str(&format!("\x1b[{row};1HABCDEFGH"));
    }
    term.feed_str("\x1b[2*x");
    // DECCARA: set Bold (1) and Underline (4) inside rect rows 2..3, cols 3..5 (1-based).
    term.feed_str("\x1b[2;3;3;5;1;4$r");
    let snap = term.snapshot(false);
    let s_in = snap.styles.get(snap.lines[1].cells[2].style_id);
    assert!(s_in.flags.contains(StyleFlags::BOLD));
    assert_eq!(s_in.underline_style, UnderlineStyle::Single);
    // Outside rect (col 1 on row 2) remains default.
    let s_out = snap.styles.get(snap.lines[1].cells[1].style_id);
    assert!(!s_out.flags.contains(StyleFlags::BOLD));

    // DECRARA: reverse Bold (1) and Inverse (7) on the same rectangle.
    term.feed_str("\x1b[2;3;3;5;1;7$t");
    let snap2 = term.snapshot(false);
    let s_rev = snap2.styles.get(snap2.lines[1].cells[2].style_id);
    assert!(!s_rev.flags.contains(StyleFlags::BOLD));
    assert!(s_rev.flags.contains(StyleFlags::INVERSE));
    assert_eq!(s_rev.underline_style, UnderlineStyle::Single);
}

#[test]
fn mode_2026_watchdog_bidi_reordering_and_osc22_pointer_shapes() {
    use std::time::{Duration, Instant};

    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);
    let pointer_changes = Arc::new(Mutex::new(Vec::<PointerShape>::new()));
    let p = Arc::clone(&pointer_changes);

    let mut term = Terminal::new(20, 4, 100);
    term.sync_output_timeout = Duration::from_millis(50);
    term.callbacks = TerminalCallbacks {
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        on_pointer_shape_change: Some(Box::new(move |shape| p.lock().unwrap().push(shape))),
        ..Default::default()
    };

    // 1. Mode 2026 timeout watchdog auto-unfreezes a stalled sync frame.
    term.feed_str("before");
    term.feed_str("\x1b[?2026h\x1b[2;1Hafter");
    assert_eq!(term.snapshot(true).row_text(1), "");
    assert!(term.expire_sync_output_if_timed_out(Instant::now() + Duration::from_millis(100)));
    assert!(!term.modes.synchronized_output);
    assert_eq!(term.snapshot(true).row_text(1), "after");

    // 2. UAX #9 BiDi visual reordering reverses Hebrew runs, keeps numbers LTR, mirrors parens.
    let mut bidi_term = Terminal::new(20, 3, 100);
    // Hebrew "שלום" (shin, lamed, vav, mem) inside LTR line:
    bidi_term.feed_str("hi \u{05E9}\u{05DC}\u{05D5}\u{05DD}!");
    let snap = bidi_term.snapshot(false);
    let vis = snap.visual_row(0).unwrap();
    let vis_text = vis.plain_text(None, &snap.graphemes, true);
    assert_eq!(vis_text, "hi \u{05DD}\u{05D5}\u{05DC}\u{05E9}!");

    // Explicit RTL direction via SCP (`CSI 2 SP k`) reverses brackets cleanly.
    bidi_term.feed_str("\x1b[2 k\x1b[2;1H(\u{05D0}\u{05D1})");
    assert_eq!(bidi_term.modes.bidi_base_direction, BidiDirection::Rtl);
    let snap2 = bidi_term.snapshot(false);
    let vis2 = snap2.visual_row(1).unwrap();
    let vis2_text = vis2.plain_text(None, &snap2.graphemes, true);
    assert!(vis2_text.trim().contains("(\u{05D1}\u{05D0})"));

    // 3. Kitty OSC 22 pointer shape set / push / pop / query.
    term.feed_str("\x1b]22;pointer\x07");
    assert_eq!(term.pointer_shape(), PointerShape::Pointer);
    term.feed_str("\x1b]22;>unknown,ew-resize\x1b\\");
    assert_eq!(term.pointer_shape(), PointerShape::EwResize);
    term.feed_str("\x1b]22;?pointer,bogus,text\x07");
    assert_eq!(
        responses.lock().unwrap().last().unwrap(),
        "\x1b]22;1,0,1\x1b\\"
    );
    term.feed_str("\x1b]22;?__current__\x07");
    assert_eq!(
        responses.lock().unwrap().last().unwrap(),
        "\x1b]22;ew-resize\x1b\\"
    );
    term.feed_str("\x1b]22;<\x07");
    assert_eq!(term.pointer_shape(), PointerShape::Pointer);
    assert_eq!(
        *pointer_changes.lock().unwrap(),
        vec![
            PointerShape::Pointer,
            PointerShape::EwResize,
            PointerShape::Pointer
        ]
    );
}

#[test]
fn xtsave_xtrestore_color_stack_da3_decscnm_mode45_xtgettcap_and_wcag_contrast() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);

    let mut term = Terminal::new(6, 4, 100);
    term.callbacks = TerminalCallbacks {
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        ..Default::default()
    };

    // 1. XTSAVE / XTRESTORE (`CSI ? Pm s` / `CSI ? Pm r`)
    term.feed_str("\x1b[?2004h\x1b[?1004h\x1b[?2004;1004s");
    term.feed_str("\x1b[?2004l\x1b[?1004l");
    assert!(!term.modes.bracketed_paste);
    assert!(!term.modes.focus_events);
    term.feed_str("\x1b[?2004;1004r");
    assert!(term.modes.bracketed_paste);
    assert!(term.modes.focus_events);

    // 2. XTPUSHCOLORS / XTPOPCOLORS / XTREPORTCOLORS (`CSI # P/Q/R`)
    let orig_c1 = term.palette.colors[1];
    term.feed_str("\x1b[#P\x1b]4;1;#112233\x07\x1b[#R");
    assert_eq!(term.palette.colors[1], TerminalRgb::new(0x11, 0x22, 0x33));
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[1#Q");
    term.feed_str("\x1b[#Q");
    assert_eq!(term.palette.colors[1], orig_c1);

    // 3. DA3 (`CSI = c`)
    term.feed_str("\x1b[=c");
    assert_eq!(
        responses.lock().unwrap().last().unwrap(),
        "\x1bP!|52555354\x1b\\"
    );

    // 4. DECSCNM (Mode 5 reverse video) swaps resolved fg/bg.
    term.feed_str("\x1b[1;1HA");
    let before = term.snapshot(false).cell(0, 0, false).unwrap();
    term.feed_str("\x1b[?5h");
    let after = term.snapshot(false).cell(0, 0, false).unwrap();
    assert_eq!(after.foreground, before.background);
    assert_eq!(after.background, before.foreground);
    term.feed_str("\x1b[?5l");

    // 5. Mode 45 reverse wraparound on backspace across soft-wrapped line.
    term.feed_str("\x1b[2J\x1b[1;1H\x1b[?45h1234567");
    assert_eq!(term.primary_screen.cursor.row, 1);
    assert_eq!(term.primary_screen.cursor.col, 1);
    term.feed_str("\x08\x08Z");
    assert_eq!(term.primary_screen.cursor.row, 0);
    assert_eq!(term.snapshot(false).row_text(0), "12345Z");

    // 6. Richer XTGETTCAP (`setrgbf` = 73657472676266, `Smol` = 536d6f6c) + terminfo const.
    term.feed_str("\x1bP+q73657472676266;536d6f6c\x1b\\");
    let resps = responses.lock().unwrap();
    assert!(
        resps
            .iter()
            .any(|s| s.starts_with("\x1bP1+r73657472676266="))
    );
    assert!(resps.iter().any(|s| s.starts_with("\x1bP1+r536d6f6c=")));
    assert!(XTERM_RUSTTY_TERMINFO.contains("xterm-rustty|"));

    // 7. WCAG 2.1 minimum contrast enforcement clamps low-contrast dark blue on black to >= 4.5:1.
    let dark_bg = TerminalRgb::new(10, 10, 15);
    let low_fg = TerminalRgb::new(20, 20, 40);
    assert!(low_fg.contrast_ratio(dark_bg) < 2.0);
    let boosted = low_fg.ensure_contrast(dark_bg, 4.5);
    assert!(boosted.contrast_ratio(dark_bg) >= 4.5);
}

#[test]
fn osc5522_rich_clipboard_osc1337_extras_and_osc133a_prompt_options() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);
    let clips = Arc::new(Mutex::new(Vec::<RichClipboardRequest>::new()));
    let c = Arc::clone(&clips);
    let vars = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let v = Arc::clone(&vars);
    let attn = Arc::new(Mutex::new(Vec::<AttentionRequest>::new()));
    let a = Arc::clone(&attn);

    let mut term = Terminal::with_configuration(
        TerminalConfiguration {
            cols: 80,
            rows: 10,
            max_scrollback: 100,
            // This test exercises the OSC 5522 read round-trip; the secure
            // `Terminal::new` default is WriteOnly, which denies reads.
            clipboard_policy: ClipboardPolicy::Allow,
            ..TerminalConfiguration::default()
        },
        TerminalCallbacks::default(),
    );
    term.callbacks = TerminalCallbacks {
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        on_rich_clipboard_request: Some(Box::new(move |req| c.lock().unwrap().push(req))),
        on_user_var_change: Some(Box::new(move |k, val| v.lock().unwrap().push((k, val)))),
        on_attention_request: Some(Box::new(move |req| a.lock().unwrap().push(req))),
        ..Default::default()
    };

    // 1. OSC 5522 chunked write + read query.
    // "image/png" -> aW1hZ2UvcG5n ; "hello" -> aGVsbG8= ; " world" -> IHdvcmxk
    term.feed_str("\x1b]5522;type=write:loc=clipboard:id=req1:mime=aW1hZ2UvcG5n;\x1b\\");
    assert_eq!(
        responses.lock().unwrap().last().unwrap(),
        "\x1b]5522;type=write:status=OK:id=req1\x1b\\"
    );
    term.feed_str("\x1b]5522;type=wdata;aGVsbG8=\x1b\\");
    term.feed_str("\x1b]5522;type=wdata;IHdvcmxk\x1b\\");
    term.feed_str("\x1b]5522;type=wdata;\x1b\\");
    // "text/plain image/png" -> dGV4dC9wbGFpbiBpbWFnZS9wbmc=
    term.feed_str("\x1b]5522;type=read:loc=primary:id=req2;dGV4dC9wbGFpbiBpbWFnZS9wbmc=\x1b\\");
    {
        let list = clips.lock().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0],
            RichClipboardRequest::Write {
                location: ClipboardLocation::Clipboard,
                mime: "image/png".to_string(),
                data: b"hello world".to_vec(),
                id: Some("req1".to_string()),
            }
        );
        assert_eq!(
            list[1],
            RichClipboardRequest::Read {
                location: ClipboardLocation::Primary,
                mimes: vec!["text/plain".to_string(), "image/png".to_string()],
                id: Some("req2".to_string()),
            }
        );
    }

    // 2. OSC 1337 SetUserVar, CurrentDir, RemoteHost, RequestAttention.
    term.feed_str("\x1b]1337;SetUserVar=gitBranch=bWFpbg==\x07");
    term.feed_str("\x1b]1337;CurrentDir=/tmp/project\x07");
    term.feed_str("\x1b]1337;RemoteHost=alice@devbox\x07");
    term.feed_str("\x1b]1337;RequestAttention=fireworks\x07");
    assert_eq!(
        term.user_vars.get("gitBranch").map(String::as_str),
        Some("main")
    );
    assert_eq!(term.working_directory.as_deref(), Some("/tmp/project"));
    assert_eq!(term.working_directory_host.as_deref(), Some("devbox"));
    assert_eq!(
        *vars.lock().unwrap(),
        vec![("gitBranch".into(), "main".into())]
    );
    assert_eq!(*attn.lock().unwrap(), vec![AttentionRequest::Once]);

    // 3. OSC 133;A options (`k=i|c|s|r`, `aid=`, `cl=`).
    term.feed_str("\x1b]133;A;k=i;aid=sh-1;cl=line\x07$ first\r\n");
    term.feed_str("\x1b]133;A;k=c\x07> cont\r\n");
    term.feed_str("\x1b]133;A;k=s\x07? sec\r\n");
    term.feed_str("\x1b]133;A;k=i\x07$ second");
    assert_eq!(term.last_prompt_aid.as_deref(), Some("sh-1"));
    assert_eq!(term.last_prompt_click_mode.as_deref(), Some("line"));
    assert_eq!(
        term.primary_screen.lines[1].prompt_kind,
        PromptKind::Continuation
    );
    assert_eq!(
        term.primary_screen.lines[2].prompt_kind,
        PromptKind::Secondary
    );
    // Primary prompt navigation skips continuation and secondary prompts.
    assert_eq!(term.prompt_line_indices(), vec![0, 3]);
}

#[test]
fn esctest_decawm_pending_wrap_decom_tabs_decstr_and_decrqss_roundtrip() {
    let responses = Arc::new(Mutex::new(Vec::<String>::new()));
    let r = Arc::clone(&responses);

    let mut term = Terminal::new(10, 5, 100);
    term.callbacks = TerminalCallbacks {
        on_response_bytes: Some(Box::new(move |b| {
            r.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&b).into_owned());
        })),
        ..Default::default()
    };

    // 1. DECAWM pending-wrap: printing 10 chars on 10-col row stays on row 0 with pending_wrap,
    //    and BS cancels pending_wrap without moving left off column 9.
    term.feed_str("0123456789");
    assert_eq!(term.primary_screen.cursor.row, 0);
    assert_eq!(term.primary_screen.cursor.col, 9);
    assert!(term.primary_screen.cursor.pending_wrap);
    term.feed_str("\x08X");
    assert_eq!(term.primary_screen.cursor.row, 0);
    assert_eq!(term.snapshot(false).row_text(0), "012345678X");

    // 2. DECOM origin mode clamps CUP and reports margin-relative CPR (`CSI 6 n`).
    term.feed_str("\x1b[?69h\x1b[2;4r\x1b[3;8s\x1b[?6h");
    term.feed_str("\x1b[2;3H\x1b[6n");
    assert_eq!(term.primary_screen.cursor.row, 2);
    assert_eq!(term.primary_screen.cursor.col, 4);
    assert_eq!(responses.lock().unwrap().last().unwrap(), "\x1b[2;3R");

    // 3. HTS / TBC / CHT / CBT tab stop manipulation inside left/right margins.
    term.feed_str("\x1b[3g\x1b[1;4H\x1bH\x1b[1;1H\x1b[I");
    assert_eq!(term.primary_screen.cursor.col, 5);
    term.feed_str("\x1b[Z");
    assert_eq!(term.primary_screen.cursor.col, 2);

    // 4. DECRQSS round-trip for SGR, DECSTBM, DECSLRM, DECSCUSR, and DECSCA.
    term.feed_str("\x1b[1;4:3;38:2::10:20:30m\x1b[5 q\x1b[1\"q");
    term.feed_str("\x1bP$qm\x1b\\\x1bP$qr\x1b\\\x1bP$qs\x1b\\\x1bP$q q\x1b\\\x1bP$q\"q\x1b\\");
    {
        let resps = responses.lock().unwrap();
        assert!(
            resps
                .iter()
                .any(|s| s.contains("4:3") && s.contains("38:2::10:20:30"))
        );
        assert!(resps.iter().any(|s| s == "\x1bP1$r2;4r\x1b\\"));
        assert!(resps.iter().any(|s| s == "\x1bP1$r3;8s\x1b\\"));
        assert!(resps.iter().any(|s| s == "\x1bP1$r5 q\x1b\\"));
        assert!(resps.iter().any(|s| s == "\x1bP1$r1\"q\x1b\\"));
    }

    // 5. DECSTR soft reset clears origin mode, margins, protection, and style while keeping text.
    term.feed_str("\x1b[!p");
    assert!(!term.modes.origin_mode);
    assert!(!term.modes.left_right_margin_mode);
    assert!(!term.primary_screen.cursor.protected);
    assert_eq!(term.snapshot(false).row_text(0), "012345678X");
}

#[test]
fn shell_integration_uses_private_0700_dir_and_atomic_writes() {
    use rustty::{ShellCommand, ShellIntegration};

    let tmp = std::env::temp_dir().join(format!(
        "rustty-shell-hardening-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let cmd = ShellIntegration::apply(ShellCommand::new("/bin/zsh"), Some(&tmp));
    assert_eq!(
        cmd.environment
            .get("RUSTTY_SHELL_INTEGRATION")
            .map(String::as_str),
        Some("1")
    );
    let zdot = tmp.join("zsh");
    assert!(zdot.join(".zshrc").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let file_mode = std::fs::metadata(zdot.join(".zshrc"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
