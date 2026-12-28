//! VT500 / xterm / Ghostty conformance regression tests and throughput smoke checks.

use std::sync::{Arc, Mutex};

use rustty::{
    DesktopNotification, LineSize, NotificationOccasion, ProgressState, Terminal, TerminalCallbacks,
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

    // Plain OSC 9;<msg> fires an unfocused DesktopNotification without altering progress.
    term.feed_str("\x1b]9;Build complete\x07");
    assert_eq!(term.progress, ProgressState::Normal(50));
    {
        let list = notifs.lock().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "");
        assert_eq!(list[0].body, "Build complete");
        assert_eq!(list[0].occasion, NotificationOccasion::Unfocused);
    }

    // OSC 777;notify;<title>;<body> fires a titled unfocused DesktopNotification.
    term.feed_str("\x1b]777;notify;Tests;All 42 passed\x1b\\");
    {
        let list = notifs.lock().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].title, "Tests");
        assert_eq!(list[1].body, "All 42 passed");
        assert_eq!(list[1].occasion, NotificationOccasion::Unfocused);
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
