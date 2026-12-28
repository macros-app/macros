#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::{
    GridPoint, ScreenBuffer, SelectionMode, Side, Terminal, TerminalSelection, UrlDetector,
};

#[derive(Arbitrary, Debug)]
enum FuzzSide {
    Left,
    Right,
}

impl From<FuzzSide> for Side {
    fn from(value: FuzzSide) -> Self {
        match value {
            FuzzSide::Left => Side::Left,
            FuzzSide::Right => Side::Right,
        }
    }
}

#[derive(Arbitrary, Debug)]
enum FuzzSelectionMode {
    Character,
    Word,
    Line,
    Block,
}

impl From<FuzzSelectionMode> for SelectionMode {
    fn from(value: FuzzSelectionMode) -> Self {
        match value {
            FuzzSelectionMode::Character => SelectionMode::Character,
            FuzzSelectionMode::Word => SelectionMode::Word,
            FuzzSelectionMode::Line => SelectionMode::Line,
            FuzzSelectionMode::Block => SelectionMode::Block,
        }
    }
}

#[derive(Arbitrary, Debug)]
enum TermOp {
    Feed(Vec<u8>),
    Resize {
        cols: u8,
        rows: u8,
        px_w: u16,
        px_h: u16,
    },
    ScrollDisplay(i16),
    SetDisplayOffset(u16),
    ScrollToAbsoluteLine(u16),
    ScrollToBottom,
    ClearScrollback,
    HardReset,
    Snapshot {
        respecting_sync: bool,
        offset: Option<u16>,
    },
    Select {
        anchor_line: u16,
        anchor_col: u16,
        head_line: u16,
        head_col: u16,
        anchor_side: FuzzSide,
        head_side: FuzzSide,
        mode: FuzzSelectionMode,
    },
    WordSelect {
        line: u16,
        col: u16,
    },
    Search {
        query: String,
        case_sensitive: bool,
    },
    TextRange {
        start: u16,
        end: u16,
    },
    CompactTables,
    TickAnimations(u16),
    ReportNotificationActivated {
        id: String,
        button: Option<u8>,
    },
    ReportNotificationClosed {
        id: String,
    },
}

#[derive(Arbitrary, Debug)]
struct FuzzProgram {
    init_cols: u8,
    init_rows: u8,
    max_scrollback: u8,
    ops: Vec<TermOp>,
}

fn check_screen(screen: &ScreenBuffer) {
    let rows = screen.rows();
    let cols = screen.cols();
    assert!(rows >= 1);
    assert!(cols >= 1);
    assert_eq!(screen.lines.len(), rows);
    assert!(screen.cursor.row < rows);
    assert!(screen.cursor.col < cols);
    assert!(screen.scroll_top <= screen.scroll_bottom && screen.scroll_bottom < rows);
    assert!(screen.scroll_left <= screen.scroll_right && screen.scroll_right < cols);

    for (r, row) in screen.lines.iter().enumerate() {
        assert_eq!(row.cells.len(), cols);
        for (c, cell) in row.cells.iter().enumerate() {
            if cell.is_wide() {
                assert!(
                    c + 1 < cols && row.cells[c + 1].is_wide_spacer(),
                    "broken wide lead at ({r}, {c}) with cols={cols}"
                );
            }
            if cell.is_wide_spacer() {
                assert!(
                    c > 0 && row.cells[c - 1].is_wide(),
                    "orphan wide spacer at ({r}, {c}) with cols={cols}"
                );
            }
        }
    }
}

fuzz_target!(|program: FuzzProgram| {
    let cols = (program.init_cols as usize % 120).max(1);
    let rows = (program.init_rows as usize % 40).max(1);
    let scrollback = program.max_scrollback as usize % 128;

    let mut term = Terminal::new(cols, rows, scrollback);

    for op in program.ops.into_iter().take(48) {
        match op {
            TermOp::Feed(bytes) => {
                let slice = &bytes[..bytes.len().min(512)];
                term.feed(slice);
            }
            TermOp::Resize {
                cols,
                rows,
                px_w,
                px_h,
            } => {
                let c = (cols as usize % 140).max(1);
                let r = (rows as usize % 50).max(1);
                term.resize(c, r, px_w as usize, px_h as usize);
            }
            TermOp::ScrollDisplay(delta) => {
                term.scroll_display(delta as i32);
            }
            TermOp::SetDisplayOffset(off) => {
                term.set_display_offset(off as usize);
            }
            TermOp::ScrollToAbsoluteLine(line) => {
                term.scroll_to_absolute_line(line as usize);
            }
            TermOp::ScrollToBottom => {
                term.scroll_to_bottom();
            }
            TermOp::ClearScrollback => {
                term.clear_scrollback();
            }
            TermOp::HardReset => {
                term.hard_reset();
            }
            TermOp::Snapshot {
                respecting_sync,
                offset,
            } => {
                let snap = match offset {
                    Some(off) => term.snapshot_at_offset(off as usize),
                    None => term.snapshot(respecting_sync),
                };
                assert_eq!(snap.lines.len(), snap.rows);
                let _ = snap.resolve_unicode_placeholders();
                for r in 0..snap.rows {
                    let row_text = snap.row_text(r);
                    let _ = UrlDetector::detect_urls(&row_text, r);
                    let _ = snap.styled_runs_for_row(r, None, None);
                    let _ = snap.cell(0, r, false);
                    let _ = snap.hyperlink(0, r);
                }
            }
            TermOp::Select {
                anchor_line,
                anchor_col,
                head_line,
                head_col,
                anchor_side,
                head_side,
                mode,
            } => {
                let sel = TerminalSelection {
                    anchor: GridPoint::new(anchor_line as usize, anchor_col as usize),
                    anchor_side: anchor_side.into(),
                    head: GridPoint::new(head_line as usize, head_col as usize),
                    head_side: head_side.into(),
                    mode: mode.into(),
                };
                let _ = sel.extract_text(term.active_screen(), &term.graphemes);
                let snap = term.snapshot(false);
                if snap.rows > 0 {
                    let _ = snap.styled_runs_for_row(0, Some(&sel), None);
                }
            }
            TermOp::WordSelect { line, col } => {
                let sel = TerminalSelection::word_selection(
                    GridPoint::new(line as usize, col as usize),
                    term.active_screen(),
                    &term.graphemes,
                );
                let _ = sel.extract_text(term.active_screen(), &term.graphemes);
            }
            TermOp::Search {
                query,
                case_sensitive,
            } => {
                // Keep search queries small to avoid quadratic blowup on huge inputs.
                let q: String = query.chars().take(32).collect();
                let matches = term.search_matches(&q, case_sensitive);
                let total = term.active_screen().total_lines();
                for m in &matches {
                    assert!(m.line < total, "search match line out of bounds");
                }
            }
            TermOp::TextRange { start, end } => {
                let _ = term.text_in_line_range(start as usize..end as usize);
            }
            TermOp::CompactTables => {
                let before = term.visible_text_hash();
                term.compact_tables();
                assert_eq!(
                    term.visible_text_hash(),
                    before,
                    "compact_tables altered visible_text_hash"
                );
            }
            TermOp::TickAnimations(delta_ms) => {
                let _ = term.next_animation_delay_ms();
                let _ = term.tick_animations(u64::from(delta_ms));
            }
            TermOp::ReportNotificationActivated { id, button } => {
                let clean: String = id.chars().take(32).collect();
                term.report_notification_activated(&clean, button.map(usize::from));
            }
            TermOp::ReportNotificationClosed { id } => {
                let clean: String = id.chars().take(32).collect();
                term.report_notification_closed(&clean);
            }
        }

        check_screen(&term.primary_screen);
        check_screen(&term.alternate_screen);
        assert!(
            term.display_offset() <= term.primary_screen.scrollback.len(),
            "display_offset exceeds scrollback length"
        );
    }
});
