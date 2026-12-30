#![no_main]

use libfuzzer_sys::fuzz_target;
use rustty::{
    Cell, CellFlags, ClipboardPolicy, GridPoint, ScreenBuffer, Terminal, TerminalCallbacks,
    TerminalConfiguration,
};

fn new_fuzz_terminal(cols: usize, rows: usize, max_scrollback: usize) -> Terminal {
    Terminal::with_configuration(
        TerminalConfiguration {
            cols,
            rows,
            max_scrollback,
            clipboard_policy: ClipboardPolicy::Allow,
            // Never touch host filesystem paths or POSIX shared memory during fuzzing.
            allow_file_graphics_transfer: false,
            ..TerminalConfiguration::default()
        },
        TerminalCallbacks::default(),
    )
}

fn assert_row_cell_invariants(cells: &[Cell], context: &str, term: &Terminal) {
    let cols = cells.len();
    for (c, cell) in cells.iter().enumerate() {
        if cell.is_wide() {
            assert!(
                c + 1 < cols,
                "wide lead cell at last column {c} of {context} (cols={cols})"
            );
            assert!(
                cells[c + 1].is_wide_spacer(),
                "wide lead cell at ({context}, {c}) not followed by WIDE_SPACER"
            );
        }
        if cell.is_wide_spacer() {
            assert!(c > 0, "orphan WIDE_SPACER at col 0 of {context}");
            assert!(
                cells[c - 1].is_wide(),
                "orphan WIDE_SPACER at ({context}, {c}) not preceded by WIDE"
            );
        }
        if cell.is_scaled_lead() {
            assert!(
                term.scaled_runs.get(cell.codepoint).is_some(),
                "SCALED_LEAD at ({context}, {c}) references missing scaled_runs entry {}",
                cell.codepoint
            );
        }
        if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            assert!(
                cell.codepoint > 0 && (cell.codepoint as usize) < term.graphemes.len(),
                "HAS_GRAPHEME at ({context}, {c}) references out-of-bounds grapheme {}",
                cell.codepoint
            );
        }
        if cell.hyperlink_id != 0 {
            assert!(
                term.hyperlinks.get(cell.hyperlink_id).is_some(),
                "cell at ({context}, {c}) references missing hyperlink {}",
                cell.hyperlink_id
            );
        }
        assert!(
            (cell.style_id as usize) < term.styles.len(),
            "cell at ({context}, {c}) references out-of-bounds style {}",
            cell.style_id
        );
    }
}

fn assert_screen_invariants(screen: &ScreenBuffer, label: &str, term: &Terminal) {
    let rows = screen.rows();
    let cols = screen.cols();
    assert!(rows >= 1, "{label}: rows must be >= 1");
    assert!(cols >= 1, "{label}: cols must be >= 1");
    assert_eq!(
        screen.lines.len(),
        rows,
        "{label}: viewport line count must equal rows"
    );
    assert!(
        screen.cursor.row < rows,
        "{label}: cursor.row {} out of bounds for rows {}",
        screen.cursor.row,
        rows
    );
    assert!(
        screen.cursor.col < cols,
        "{label}: cursor.col {} out of bounds for cols {}",
        screen.cursor.col,
        cols
    );
    assert!(
        screen.scroll_top <= screen.scroll_bottom && screen.scroll_bottom < rows,
        "{label}: invalid vertical scroll margins: {}..={} (rows={})",
        screen.scroll_top,
        screen.scroll_bottom,
        rows
    );
    assert!(
        screen.scroll_left <= screen.scroll_right && screen.scroll_right < cols,
        "{label}: invalid horizontal scroll margins: {}..={} (cols={})",
        screen.scroll_left,
        screen.scroll_right,
        cols
    );

    for (r, row) in screen.lines.iter().enumerate() {
        assert_eq!(
            row.cells.len(),
            cols,
            "{label}: row {r} cell count {} != cols {cols}",
            row.cells.len()
        );
        assert_row_cell_invariants(&row.cells, label, term);
    }

    for i in 0..screen.scrollback.len() {
        let row = screen
            .scrollback
            .get(i)
            .expect("scrollback index within len must exist");
        assert!(
            row.cells.len() <= row.logical_cols,
            "{label}: scrollback row {i} cells len {} > logical_cols {}",
            row.cells.len(),
            row.logical_cols
        );
        assert_row_cell_invariants(row.cells, label, term);
    }
}

fuzz_target!(|data: &[u8]| {
    // Cap input size so libFuzzer stays fast and avoids multi-megabyte allocations.
    if data.len() > 16_384 {
        return;
    }

    // 1. Feed entire slice at once on a compact grid (16x6, scrollback 32) so
    //    wrapping, scrolling, ring eviction, and wide-char boundaries trigger often.
    let mut bulk = new_fuzz_terminal(16, 6, 32);
    bulk.feed(data);

    assert_screen_invariants(&bulk.primary_screen, "primary", &bulk);
    assert_screen_invariants(&bulk.alternate_screen, "alternate", &bulk);

    // Exercise snapshot, BiDi visual rows, placeholder resolution, prompt/URL queries,
    // animation ticking, and table GC.
    let snap_sync = bulk.snapshot(true);
    let snap_live = bulk.snapshot(false);
    let _ = snap_sync.visible_text();
    let _ = snap_live.visible_text();
    let _ = snap_live.resolve_unicode_placeholders();
    let _ = bulk.visible_text_hash();
    let _ = bulk.next_animation_delay_ms();
    let _ = bulk.last_command_output();
    let _ = bulk.prompt_line_indices();
    let _ = bulk.url_at(GridPoint::new(bulk.active_screen().scrollback.len(), 0));
    for r in 0..snap_live.rows {
        let _ = snap_live.styled_runs_for_row(r, None, None);
        if let Some(vrow) = snap_live.visual_row(r) {
            assert_eq!(vrow.cells.len(), snap_live.cols);
            let _ = snap_live.styled_runs(&vrow, None, None);
        }
    }

    // 2. Differential streaming check: splitting PTY reads at arbitrary boundaries
    //    must produce identical terminal screen state, cursor, and modes.
    let mut chunked = new_fuzz_terminal(16, 6, 32);
    let chunk_sizes = [1usize, 2, 3, 5, 1, 7, 13, 1];
    let mut pos = 0usize;
    let mut ci = 0usize;
    while pos < data.len() {
        let len = chunk_sizes[ci % chunk_sizes.len()].min(data.len() - pos);
        chunked.feed(&data[pos..pos + len]);
        pos += len;
        ci += 1;
    }

    assert_eq!(
        bulk.modes, chunked.modes,
        "bulk vs chunked TerminalModes diverged"
    );
    assert_eq!(
        bulk.active_screen().cursor,
        chunked.active_screen().cursor,
        "bulk vs chunked cursor diverged"
    );
    assert_eq!(
        bulk.visible_text_hash(),
        chunked.visible_text_hash(),
        "bulk vs chunked visible_text_hash diverged"
    );
    assert_eq!(
        bulk.primary_screen.scrollback.len(),
        chunked.primary_screen.scrollback.len(),
        "bulk vs chunked scrollback len diverged"
    );
    assert_eq!(bulk.title, chunked.title, "bulk vs chunked title diverged");

    // 3. Post-compaction & animation tick sanity (must preserve visible_text_hash & invariants).
    let hash_before_gc = bulk.visible_text_hash();
    bulk.compact_tables();
    assert_eq!(
        bulk.visible_text_hash(),
        hash_before_gc,
        "compact_tables altered visible_text_hash"
    );
    assert_screen_invariants(&bulk.primary_screen, "primary-gc", &bulk);
    assert_screen_invariants(&bulk.alternate_screen, "alternate-gc", &bulk);
    let _ = bulk.tick_animations(50);
});
