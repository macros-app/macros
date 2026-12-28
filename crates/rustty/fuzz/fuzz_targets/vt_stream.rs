#![no_main]

use libfuzzer_sys::fuzz_target;
use rustty::{ScreenBuffer, Terminal};

fn assert_screen_invariants(screen: &ScreenBuffer) {
    let rows = screen.rows();
    let cols = screen.cols();
    assert!(rows >= 1, "rows must be >= 1");
    assert!(cols >= 1, "cols must be >= 1");
    assert_eq!(
        screen.lines.len(),
        rows,
        "viewport line count must equal rows"
    );
    assert!(
        screen.cursor.row < rows,
        "cursor.row {} out of bounds for rows {}",
        screen.cursor.row,
        rows
    );
    assert!(
        screen.cursor.col < cols,
        "cursor.col {} out of bounds for cols {}",
        screen.cursor.col,
        cols
    );
    assert!(
        screen.scroll_top <= screen.scroll_bottom && screen.scroll_bottom < rows,
        "invalid vertical scroll margins: {}..={} (rows={})",
        screen.scroll_top,
        screen.scroll_bottom,
        rows
    );
    assert!(
        screen.scroll_left <= screen.scroll_right && screen.scroll_right < cols,
        "invalid horizontal scroll margins: {}..={} (cols={})",
        screen.scroll_left,
        screen.scroll_right,
        cols
    );

    for (r, row) in screen.lines.iter().enumerate() {
        assert_eq!(
            row.cells.len(),
            cols,
            "row {r} cell count {} != cols {cols}",
            row.cells.len()
        );
        for (c, cell) in row.cells.iter().enumerate() {
            if cell.is_wide() {
                assert!(
                    c + 1 < cols,
                    "wide lead cell at last column {c} of row {r} (cols={cols})"
                );
                assert!(
                    row.cells[c + 1].is_wide_spacer(),
                    "wide lead cell at ({r}, {c}) not followed by WIDE_SPACER"
                );
            }
            if cell.is_wide_spacer() {
                assert!(c > 0, "orphan WIDE_SPACER at col 0 of row {r}");
                assert!(
                    row.cells[c - 1].is_wide(),
                    "orphan WIDE_SPACER at ({r}, {c}) not preceded by WIDE"
                );
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    // Cap input size so libFuzzer stays fast and avoids multi-megabyte allocations.
    if data.len() > 16_384 {
        return;
    }

    // 1. Feed entire slice at once on a compact grid (16x6, scrollback 32) so
    //    wrapping, scrolling, ring eviction, and wide-char boundaries trigger often.
    let mut bulk = Terminal::new(16, 6, 32);
    bulk.feed(data);

    assert_screen_invariants(&bulk.primary_screen);
    assert_screen_invariants(&bulk.alternate_screen);

    // Exercise snapshot & rendering helpers on the final state.
    let snap_sync = bulk.snapshot(true);
    let snap_live = bulk.snapshot(false);
    let _ = snap_sync.visible_text();
    let _ = snap_live.visible_text();
    let _ = bulk.visible_text_hash();
    for r in 0..snap_live.rows {
        let _ = snap_live.styled_runs_for_row(r, None, None);
    }

    // 2. Differential streaming check: splitting PTY reads at arbitrary boundaries
    //    must produce identical terminal screen state, cursor, and modes.
    let mut chunked = Terminal::new(16, 6, 32);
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
});
