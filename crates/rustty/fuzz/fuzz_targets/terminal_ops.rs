#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::base64;
use rustty::{
    Cell, CellFlags, ClipboardPolicy, GridPoint, KITTY_PLACEHOLDER_CHAR, ScreenBuffer,
    SelectionMode, Side, Terminal, TerminalCallbacks, TerminalConfiguration, TerminalSelection,
    TerminalTheme, UrlDetector, index_to_diacritic,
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
    TakeSnapshot {
        respecting_sync: bool,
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
    SearchRegex {
        pattern: String,
        case_sensitive: bool,
    },
    UrlAt {
        line: u16,
        col: u16,
    },
    PromptQueries {
        row: u16,
        col: u16,
    },
    SetColorScheme(bool),
    PlaceUnicodePlaceholder {
        image_id: u16,
        placement_id: u8,
        cols: u8,
        rows: u8,
        with_diacritics: bool,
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
    ambiguous_width_is_wide: bool,
    min_contrast_mode: u8,
    ops: Vec<TermOp>,
}

fn check_cells(cells: &[Cell], term: &Terminal) {
    let cols = cells.len();
    for (c, cell) in cells.iter().enumerate() {
        if cell.is_wide() {
            assert!(
                c + 1 < cols && cells[c + 1].is_wide_spacer(),
                "broken wide lead at col {c} with cols={cols}"
            );
        }
        if cell.is_wide_spacer() {
            assert!(
                c > 0 && cells[c - 1].is_wide(),
                "orphan wide spacer at col {c} with cols={cols}"
            );
        }
        if cell.is_scaled_lead() {
            assert!(
                term.scaled_runs.get(cell.codepoint).is_some(),
                "SCALED_LEAD references missing scaled_runs entry {}",
                cell.codepoint
            );
        }
        if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            assert!(
                cell.codepoint > 0 && (cell.codepoint as usize) < term.graphemes.len(),
                "HAS_GRAPHEME references out-of-bounds grapheme {}",
                cell.codepoint
            );
        }
        if cell.hyperlink_id != 0 {
            assert!(
                term.hyperlinks.get(cell.hyperlink_id).is_some(),
                "cell references missing hyperlink {}",
                cell.hyperlink_id
            );
        }
        assert!(
            (cell.style_id as usize) < term.styles.len(),
            "cell references out-of-bounds style {}",
            cell.style_id
        );
    }
}

fn check_screen(screen: &ScreenBuffer, term: &Terminal) {
    let rows = screen.rows();
    let cols = screen.cols();
    assert!(rows >= 1);
    assert!(cols >= 1);
    assert_eq!(screen.lines.len(), rows);
    assert!(screen.cursor.row < rows);
    assert!(screen.cursor.col < cols);
    assert!(screen.scroll_top <= screen.scroll_bottom && screen.scroll_bottom < rows);
    assert!(screen.scroll_left <= screen.scroll_right && screen.scroll_right < cols);

    for row in &screen.lines {
        assert_eq!(row.cells.len(), cols);
        check_cells(&row.cells, term);
    }
    for i in 0..screen.scrollback.len() {
        let row = screen
            .scrollback
            .get(i)
            .expect("scrollback row within len must exist");
        assert!(row.cells.len() <= row.logical_cols);
        check_cells(row.cells, term);
    }
}

fuzz_target!(|program: FuzzProgram| {
    let cols = (program.init_cols as usize % 120).max(1);
    let rows = (program.init_rows as usize % 40).max(1);
    let scrollback = program.max_scrollback as usize % 128;

    let mut theme = TerminalTheme::default();
    theme.minimum_contrast_x10 = match program.min_contrast_mode % 3 {
        1 => 45,
        2 => 70,
        _ => 0,
    };

    let mut term = Terminal::with_configuration(
        TerminalConfiguration {
            cols,
            rows,
            max_scrollback: scrollback,
            theme,
            clipboard_policy: ClipboardPolicy::Allow,
            // Never touch host filesystem paths or POSIX shared memory during fuzzing.
            allow_file_graphics_transfer: false,
            ambiguous_width_is_wide: program.ambiguous_width_is_wide,
            ..TerminalConfiguration::default()
        },
        TerminalCallbacks::default(),
    );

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
                let _ = snap.dirty_rows();
                assert_eq!(snap.dirty_row_mask().len(), snap.rows);
                let _ = snap.resolve_unicode_placeholders();
                for r in 0..snap.rows {
                    let row_text = snap.row_text(r);
                    let _ = UrlDetector::detect_urls(&row_text, r);
                    let _ = snap.styled_runs_for_row(r, None, None);
                    if let Some(vrow) = snap.visual_row(r) {
                        assert_eq!(vrow.cells.len(), snap.cols);
                        let _ = snap.styled_runs(&vrow, None, None);
                    }
                    let _ = snap.cell(0, r, false);
                    let _ = snap.hyperlink(0, r);
                }
            }
            TermOp::TakeSnapshot { respecting_sync } => {
                let snap = term.take_snapshot(respecting_sync);
                assert_eq!(snap.lines.len(), snap.rows);
                let _ = snap.dirty_rows();
                let _ = snap.resolve_unicode_placeholders();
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
                    assert!(m.length > 0, "search match length must be > 0");
                }
            }
            TermOp::SearchRegex {
                pattern,
                case_sensitive,
            } => {
                let pat: String = pattern.chars().take(64).collect();
                if let Ok(matches) = term.search_regex(&pat, case_sensitive) {
                    let total = term.active_screen().total_lines();
                    for m in &matches {
                        assert!(m.line < total, "regex search match line out of bounds");
                        assert!(m.length > 0, "regex search match length must be > 0");
                    }
                }
            }
            TermOp::UrlAt { line, col } => {
                if let Some((url, start, end)) =
                    term.url_at(GridPoint::new(line as usize, col as usize))
                {
                    assert!(!url.is_empty(), "url_at returned empty URL");
                    assert!(start <= end, "url_at returned inverted column span");
                }
            }
            TermOp::PromptQueries { row, col } => {
                let prompts = term.prompt_line_indices();
                let total = term.active_screen().total_lines();
                for &p in &prompts {
                    assert!(p < total, "prompt line index out of bounds");
                    let _ = term.command_start_col_at(p);
                    let _ = term.command_text_at_row(p);
                }
                let _ = term.last_command_output();
                let _ = term.prompt_input_column_delta(row as usize, col as usize);
            }
            TermOp::SetColorScheme(is_dark) => {
                term.set_color_scheme(is_dark);
                assert_eq!(term.is_dark_color_scheme(), is_dark);
            }
            TermOp::PlaceUnicodePlaceholder {
                image_id,
                placement_id,
                cols: p_cols,
                rows: p_rows,
                with_diacritics,
            } => {
                let id = u32::from(image_id).max(1);
                let pid = u32::from(placement_id);
                let c = (usize::from(p_cols) % 4).max(1);
                let r = (usize::from(p_rows) % 3).max(1);
                let pixel_b64 = base64::encode(&[255u8; 16]); // 2x2 RGBA
                let apc = if pid > 0 {
                    format!(
                        "\x1b_Ga=T,f=32,s=2,v=2,i={id},p={pid},U=1,c={c},r={r};{pixel_b64}\x1b\\"
                    )
                } else {
                    format!("\x1b_Ga=T,f=32,s=2,v=2,i={id},U=1,c={c},r={r};{pixel_b64}\x1b\\")
                };
                term.feed(apc.as_bytes());
                let fg_r = (id >> 16) & 0xFF;
                let fg_g = (id >> 8) & 0xFF;
                let fg_b = id & 0xFF;
                let mut seq = format!("\x1b[38;2;{fg_r};{fg_g};{fg_b}m");
                if pid > 0 {
                    seq.push_str(&format!("\x1b[58:5:{pid}m"));
                }
                for row_i in 0..r {
                    for col_i in 0..c {
                        seq.push(KITTY_PLACEHOLDER_CHAR);
                        if with_diacritics {
                            if let Some(d_r) = index_to_diacritic(row_i) {
                                seq.push(d_r);
                            }
                            if col_i == 0
                                && let Some(d_c) = index_to_diacritic(col_i)
                            {
                                seq.push(d_c);
                            }
                        }
                    }
                    seq.push_str("\r\n");
                }
                seq.push_str("\x1b[0m");
                term.feed(seq.as_bytes());
                let snap = term.snapshot(false);
                let runs = snap.resolve_unicode_placeholders();
                for run in runs {
                    assert!(run.viewport_row < snap.rows);
                    assert!(run.viewport_col < snap.cols);
                    assert!(run.columns >= 1);
                    assert!(run.rows >= 1);
                    assert!(run.src_w >= 1 && run.src_h >= 1);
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

        check_screen(&term.primary_screen, &term);
        check_screen(&term.alternate_screen, &term);
        assert!(
            term.display_offset() <= term.primary_screen.scrollback.len(),
            "display_offset exceeds scrollback length"
        );
    }
});
