//! Immutable render snapshots, resolved cells, and style-batched horizontal runs.

use std::borrow::Cow;
use std::sync::Arc;

use crate::bidi::{BidiDirection, reorder_row_visual};
use crate::cell::{Cell, CellFlags, GraphemeTable, Hyperlink, HyperlinkTable};
use crate::config::TerminalTheme;
use crate::event::PointerShape;
use crate::grid::{CursorState, GridRow};
use crate::input::KittyKeyboardFlags;
use crate::kitty_graphics::KittyGraphicsStore;
use crate::kitty_placeholder::{ResolvedPlaceholderRun, decode_placeholder_cell};
use crate::modes::TerminalModes;
use crate::selection::TerminalSelection;
use crate::style::{
    ColorPalette, StyleFlags, StyleTable, TerminalColor, TerminalRgb, UnderlineStyle,
};
use crate::text_sizing::ScaledTextTable;

/// Immutable snapshot of a terminal's viewport and metadata for zero-lock rendering or scripting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub lines: Vec<GridRow>,
    pub scrollback_count: usize,
    /// Total scrollback rows evicted since session start (used to anchor Kitty graphics).
    pub scrollback_evicted: usize,
    /// Number of lines scrolled back into history (`0` = live bottom viewport).
    pub display_offset: usize,
    pub cursor: CursorState,
    pub styles: Arc<StyleTable>,
    pub palette: ColorPalette,
    pub theme: TerminalTheme,
    pub graphemes: Arc<GraphemeTable>,
    pub scaled_runs: Arc<ScaledTextTable>,
    pub hyperlinks: Arc<HyperlinkTable>,
    pub graphics: Arc<KittyGraphicsStore>,
    pub modes: TerminalModes,
    pub kitty_keyboard_flags: KittyKeyboardFlags,
    pub title: String,
    pub working_directory: Option<String>,
    pub pointer_shape: PointerShape,
    pub is_alternate_screen: bool,
    pub generation: u64,
}

impl TerminalSnapshot {
    /// Returns the indices of viewport rows marked dirty in this snapshot.
    pub fn dirty_rows(&self) -> Vec<usize> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.dirty.then_some(i))
            .collect()
    }

    /// Returns a per-row boolean mask (`0..rows`) indicating which viewport rows were marked dirty.
    pub fn dirty_row_mask(&self) -> Vec<bool> {
        self.lines.iter().map(|row| row.dirty).collect()
    }

    /// Returns viewport row `row` in visual left-to-right order, applying UAX #9 BiDi reordering
    /// when `modes.bidi_implicit_mode` is enabled and the row contains RTL text (zero-copy
    /// [`Cow::Borrowed`] fast path for pure-LTR rows).
    pub fn visual_row(&self, row: usize) -> Option<Cow<'_, GridRow>> {
        let grid_row = self.lines.get(row)?;
        if !self.modes.bidi_implicit_mode {
            return Some(Cow::Borrowed(grid_row));
        }
        let base_dir = if !self.modes.bidi_auto_direction
            && self.modes.bidi_base_direction == BidiDirection::Auto
        {
            BidiDirection::Ltr
        } else {
            self.modes.bidi_base_direction
        };
        match reorder_row_visual(grid_row, &self.graphemes, base_dir) {
            Some(reordered) => Some(Cow::Owned(reordered)),
            None => Some(Cow::Borrowed(grid_row)),
        }
    }

    /// Extracts the plain UTF-8 text of a viewport row (`0..rows`), trimming trailing spaces
    /// and including any `OSC 66` scaled text runs anchored on that row.
    pub fn row_text(&self, row: usize) -> String {
        let Some(grid_row) = self.lines.get(row) else {
            return String::new();
        };
        let len = grid_row.trimmed_len();
        if len == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(len);
        for &cell in &grid_row.cells[..len] {
            if cell.is_wide_spacer() || cell.is_scaled_spacer() {
                continue;
            }
            if cell.is_scaled_lead() {
                if let Some(run) = self.scaled_runs.get(cell.codepoint) {
                    out.push_str(&run.text);
                }
            } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                out.push_str(self.graphemes.get(cell.codepoint));
            } else if cell.codepoint == 0 {
                out.push(' ');
            } else if let Some(ch) = char::from_u32(cell.codepoint) {
                out.push(ch);
            }
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out
    }

    /// Returns the plain text of all visible viewport rows separated by `\n`.
    pub fn visible_text(&self) -> String {
        let mut out = Vec::with_capacity(self.lines.len());
        for r in 0..self.lines.len() {
            out.push(self.row_text(r));
        }
        out.join("\n")
    }

    /// Returns the OSC 8 hyperlink at viewport coordinates `(col, row)`, if any.
    pub fn hyperlink(&self, col: usize, row: usize) -> Option<&Hyperlink> {
        let cell = self.lines.get(row)?.cells.get(col)?;
        if cell.hyperlink_id == 0 {
            return None;
        }
        self.hyperlinks.get(cell.hyperlink_id)
    }

    /// Returns a fully resolved cell at viewport coordinates `(col, row)`, or `None` for
    /// out-of-bounds or trailing wide-character spacer cells.
    pub fn cell(&self, col: usize, row: usize, is_selected: bool) -> Option<ResolvedCell> {
        let cell = *self.lines.get(row)?.cells.get(col)?;
        if cell.is_wide_spacer() {
            return None;
        }
        Some(self.resolve_cell(cell, col, is_selected))
    }

    /// Groups viewport row `row` into contiguous [`StyledRun`]s for fast rendering.
    pub fn styled_runs_for_row(
        &self,
        row: usize,
        selection: Option<&TerminalSelection>,
        absolute_line: Option<usize>,
    ) -> Vec<StyledRun> {
        let Some(grid_row) = self.lines.get(row) else {
            return Vec::new();
        };
        let abs_line = absolute_line
            .unwrap_or_else(|| self.scrollback_count.saturating_sub(self.display_offset) + row);
        self.styled_runs(grid_row, selection, Some(abs_line))
    }

    /// Groups any [`GridRow`] into contiguous [`StyledRun`]s sharing identical visual attributes.
    pub fn styled_runs(
        &self,
        grid_row: &GridRow,
        selection: Option<&TerminalSelection>,
        absolute_line: Option<usize>,
    ) -> Vec<StyledRun> {
        let col_count = grid_row.cells.len().min(self.cols);
        if col_count == 0 {
            return Vec::new();
        }

        let mut runs = Vec::with_capacity(8);
        let mut current: Option<StyledRun> = None;
        let mut current_hyperlink_id: u16 = 0;

        for (c, &raw) in grid_row.cells.iter().enumerate().take(col_count) {
            if raw.is_wide_spacer() {
                continue;
            }

            let selected = match (selection, absolute_line) {
                (Some(sel), Some(abs)) => sel.contains(abs, c, self.cols),
                _ => false,
            };

            let (fg_rgb, bg_rgb, ul_rgb, ul_style, flags) =
                self.resolve_cell_style(raw.style_id, selected);
            let width = if raw.is_wide() { 2 } else { 1 };
            let text_ref = self.resolve_cell_text(raw, flags);
            let is_empty = text_ref.is_empty();
            let force_split = width > 1 || raw.flags.contains(CellFlags::HAS_GRAPHEME);

            if !force_split
                && let Some(run) = current.as_mut()
                && run.foreground == fg_rgb
                && run.background == bg_rgb
                && run.underline_color == ul_rgb
                && run.underline_style == ul_style
                && run.flags == flags
                && current_hyperlink_id == raw.hyperlink_id
                && run.is_selected == selected
                && run.is_blank == is_empty
            {
                text_ref.push_into(&mut run.text);
                run.cell_span += width;
                continue;
            }

            if let Some(done) = current.take() {
                runs.push(done);
            }

            let hyperlink = if raw.hyperlink_id != 0 {
                self.hyperlinks.get(raw.hyperlink_id).cloned()
            } else {
                None
            };
            let mut text =
                String::with_capacity(if force_split { text_ref.len_hint() } else { 16 });
            text_ref.push_into(&mut text);

            let next_run = StyledRun {
                start_col: c,
                cell_span: width,
                text,
                foreground: fg_rgb,
                background: bg_rgb,
                underline_color: ul_rgb,
                underline_style: ul_style,
                flags,
                hyperlink,
                is_selected: selected,
                is_blank: is_empty,
            };

            if force_split {
                runs.push(next_run);
                current_hyperlink_id = 0;
            } else {
                current_hyperlink_id = raw.hyperlink_id;
                current = Some(next_run);
            }
        }
        if let Some(done) = current {
            runs.push(done);
        }
        runs
    }

    /// Resolves Kitty Unicode placeholder runs (`U+10EEEE` + diacritics) on the visible viewport
    /// into concrete cropped image slices referencing virtual (`U=1`) placements.
    pub fn resolve_unicode_placeholders(&self) -> Vec<ResolvedPlaceholderRun> {
        let has_virtual = self.graphics.placements.iter().any(|p| p.is_virtual);
        if !has_virtual {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (vr, row) in self.lines.iter().enumerate().take(self.rows) {
            let mut c = 0usize;
            let col_count = row.cells.len().min(self.cols);
            let mut last_key: Option<(u32, u32)> = None;
            let mut last_img_row = 0usize;
            let mut last_img_col = 0usize;

            while c < col_count {
                let cell = row.cells[c];
                let Some(decoded) = decode_placeholder_cell(cell, &self.styles, &self.graphemes)
                else {
                    last_key = None;
                    c += 1;
                    continue;
                };

                let key = (decoded.image_id, decoded.placement_id);
                let (img_row, img_col) = match (decoded.row_idx, decoded.col_idx) {
                    (Some(r), Some(col)) => (r, col),
                    (Some(r), None) => {
                        if last_key == Some(key) && last_img_row == r {
                            (r, last_img_col + 1)
                        } else {
                            (r, 0)
                        }
                    }
                    (None, Some(col)) => (last_img_row, col),
                    (None, None) => {
                        if last_key == Some(key) {
                            (last_img_row, last_img_col + 1)
                        } else {
                            (0, 0)
                        }
                    }
                };
                last_key = Some(key);
                last_img_row = img_row;
                last_img_col = img_col;

                // Look up the matching virtual placement & image.
                let vpl = self.graphics.placements.iter().rev().find(|p| {
                    p.is_virtual
                        && p.image_id == decoded.image_id
                        && (decoded.placement_id == 0 || p.placement_id == decoded.placement_id)
                });
                let Some(vpl) = vpl else {
                    c += 1;
                    continue;
                };
                let Some(img) = self.graphics.images.get(&decoded.image_id) else {
                    c += 1;
                    continue;
                };

                // Coalesce contiguous horizontal placeholder cells on the same image row.
                let start_col = c;
                let mut span_cols = 1usize;
                while c + 1 < col_count {
                    let next_cell = row.cells[c + 1];
                    let Some(next_dec) =
                        decode_placeholder_cell(next_cell, &self.styles, &self.graphemes)
                    else {
                        break;
                    };
                    if next_dec.image_id != decoded.image_id
                        || next_dec.placement_id != decoded.placement_id
                    {
                        break;
                    }
                    let expected_col = img_col + span_cols;
                    let next_r = next_dec.row_idx.unwrap_or(img_row);
                    let next_c = next_dec.col_idx.unwrap_or(expected_col);
                    if next_r != img_row || next_c != expected_col {
                        break;
                    }
                    c += 1;
                    span_cols += 1;
                    last_img_col = next_c;
                }

                let virt_cols = vpl.columns.unwrap_or(1).max(1);
                let virt_rows = vpl.rows.unwrap_or(1).max(1);
                let (_, full_w, full_h, _) = img.active_frame_data();
                if full_w > 0 && full_h > 0 && img_row < virt_rows && img_col < virt_cols {
                    let base_x = vpl.src_x as usize;
                    let base_y = vpl.src_y as usize;
                    let eff_w = if vpl.src_w > 0 {
                        (vpl.src_w as usize).min(full_w.saturating_sub(base_x))
                    } else {
                        full_w.saturating_sub(base_x)
                    };
                    let eff_h = if vpl.src_h > 0 {
                        (vpl.src_h as usize).min(full_h.saturating_sub(base_y))
                    } else {
                        full_h.saturating_sub(base_y)
                    };
                    let sx0 = base_x + (eff_w * img_col) / virt_cols;
                    let sx1 = base_x + (eff_w * (img_col + span_cols).min(virt_cols)) / virt_cols;
                    let sy0 = base_y + (eff_h * img_row) / virt_rows;
                    let sy1 = base_y + (eff_h * (img_row + 1).min(virt_rows)) / virt_rows;
                    let sw = sx1.saturating_sub(sx0).max(1);
                    let sh = sy1.saturating_sub(sy0).max(1);
                    out.push(ResolvedPlaceholderRun {
                        image_id: decoded.image_id,
                        placement_id: vpl.placement_id,
                        viewport_row: vr,
                        viewport_col: start_col,
                        columns: span_cols,
                        rows: 1,
                        src_x: sx0 as u32,
                        src_y: sy0 as u32,
                        src_w: sw as u32,
                        src_h: sh as u32,
                        z_index: vpl.z_index,
                    });
                }
                c += 1;
            }
        }
        out
    }

    #[inline]
    fn resolve_cell_style(
        &self,
        style_id: u32,
        is_selected: bool,
    ) -> (
        TerminalRgb,
        TerminalRgb,
        TerminalRgb,
        UnderlineStyle,
        StyleFlags,
    ) {
        let style = self.styles.get(style_id);

        let mut fg_color = style.foreground;
        if self.theme.bold_is_bright
            && style.flags.contains(StyleFlags::BOLD)
            && let TerminalColor::Palette(idx) = fg_color
            && idx < 8
        {
            fg_color = TerminalColor::Palette(idx + 8);
        }

        let mut fg_rgb = self.palette.resolve(fg_color, true);
        let mut bg_rgb = self.palette.resolve(style.background, false);

        if style.flags.contains(StyleFlags::INVERSE) ^ self.modes.reverse_video {
            std::mem::swap(&mut fg_rgb, &mut bg_rgb);
        }

        if self.theme.minimum_contrast_x10 > 10 {
            fg_rgb =
                fg_rgb.ensure_contrast(bg_rgb, f64::from(self.theme.minimum_contrast_x10) / 10.0);
        }

        if is_selected {
            if let Some(sel_bg) = self.theme.selection_background {
                bg_rgb = sel_bg;
                if let Some(sel_fg) = self.theme.selection_foreground {
                    fg_rgb = sel_fg;
                }
            } else {
                std::mem::swap(&mut fg_rgb, &mut bg_rgb);
            }
        }

        let ul_rgb = if style.underline_color == TerminalColor::Default {
            fg_rgb
        } else {
            self.palette.resolve(style.underline_color, true)
        };

        (fg_rgb, bg_rgb, ul_rgb, style.underline_style, style.flags)
    }

    #[inline]
    fn resolve_cell_text(&self, cell: Cell, flags: StyleFlags) -> CellText<'_> {
        if cell.is_empty() || cell.is_scaled_spacer() || flags.contains(StyleFlags::INVISIBLE) {
            CellText::Empty
        } else if cell.is_scaled_lead() {
            match self.scaled_runs.get(cell.codepoint) {
                Some(r) if !r.text.is_empty() => CellText::Str(&r.text),
                _ => CellText::Empty,
            }
        } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            let s = self.graphemes.get(cell.codepoint);
            if s.is_empty() {
                CellText::Empty
            } else {
                CellText::Str(s)
            }
        } else if let Some(ch) = char::from_u32(cell.codepoint) {
            CellText::Char(ch)
        } else {
            CellText::Empty
        }
    }

    fn resolve_cell(&self, cell: Cell, col: usize, is_selected: bool) -> ResolvedCell {
        let (fg_rgb, bg_rgb, ul_rgb, ul_style, flags) =
            self.resolve_cell_style(cell.style_id, is_selected);
        let text_ref = self.resolve_cell_text(cell, flags);
        let is_empty = text_ref.is_empty();
        let text = match text_ref {
            CellText::Empty => String::new(),
            CellText::Char(ch) => ch.to_string(),
            CellText::Str(s) => s.to_string(),
        };

        let hyperlink = if cell.hyperlink_id != 0 {
            self.hyperlinks.get(cell.hyperlink_id).cloned()
        } else {
            None
        };

        ResolvedCell {
            col,
            text,
            width: if cell.is_wide() { 2 } else { 1 },
            foreground: fg_rgb,
            background: bg_rgb,
            underline_color: ul_rgb,
            underline_style: ul_style,
            flags,
            hyperlink,
            is_empty,
        }
    }
}

#[derive(Clone, Copy)]
enum CellText<'a> {
    Empty,
    Char(char),
    Str(&'a str),
}

impl CellText<'_> {
    #[inline(always)]
    fn is_empty(self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline(always)]
    fn len_hint(self) -> usize {
        match self {
            Self::Empty => 1,
            Self::Char(ch) => ch.len_utf8(),
            Self::Str(s) => s.len(),
        }
    }

    #[inline(always)]
    fn push_into(self, dst: &mut String) {
        match self {
            Self::Empty => dst.push(' '),
            Self::Char(ch) => dst.push(ch),
            Self::Str(s) => dst.push_str(s),
        }
    }
}

/// A single cell with all colors, styles, grapheme text, and hyperlink resolved for rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCell {
    pub col: usize,
    pub text: String,
    /// Cell column span (`1` for narrow cells, `2` for wide CJK / Emoji cells).
    pub width: usize,
    pub foreground: TerminalRgb,
    pub background: TerminalRgb,
    pub underline_color: TerminalRgb,
    pub underline_style: UnderlineStyle,
    pub flags: StyleFlags,
    pub hyperlink: Option<Hyperlink>,
    pub is_empty: bool,
}

/// A contiguous horizontal run of terminal cells sharing identical resolved visual attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledRun {
    pub start_col: usize,
    pub cell_span: usize,
    pub text: String,
    pub foreground: TerminalRgb,
    pub background: TerminalRgb,
    pub underline_color: TerminalRgb,
    pub underline_style: UnderlineStyle,
    pub flags: StyleFlags,
    pub hyperlink: Option<Hyperlink>,
    pub is_selected: bool,
    pub is_blank: bool,
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;

    use crate::cell::Cell;
    use crate::grid::{GridRow, ScrollbackRing};
    use crate::terminal::Terminal;

    #[test]
    fn cow_snapshots_share_arcs_dirty_rows_and_paged_scrollback_recycling() {
        let mut term = Terminal::new(40, 6, 100);
        term.feed_str("\x1b[38;2;255;0;0mRed\x1b[0m\r\n");

        // 1. Snapshots share underlying Arc tables when untouched.
        let s1 = term.snapshot(false);
        let s2 = term.snapshot(false);
        assert!(Arc::ptr_eq(&s1.styles, &s2.styles));
        assert!(Arc::ptr_eq(&s1.graphemes, &s2.graphemes));
        assert!(Arc::ptr_eq(&s1.hyperlinks, &s2.hyperlinks));
        assert!(Arc::ptr_eq(&s1.scaled_runs, &s2.scaled_runs));
        assert!(Arc::ptr_eq(&s1.graphics, &s2.graphics));

        // Mutating styles while s1 is alive triggers CoW only for styles; others remain shared.
        term.feed_str("\x1b[38;2;0;255;0mGreen\x1b[0m");
        let s3 = term.snapshot(false);
        assert!(!Arc::ptr_eq(&s1.styles, &s3.styles));
        assert!(Arc::ptr_eq(&s1.graphemes, &s3.graphemes));
        assert!(Arc::ptr_eq(&s1.hyperlinks, &s3.hyperlinks));
        assert!(Arc::ptr_eq(&s1.graphics, &s3.graphics));
        assert_eq!(s1.row_text(1), "");
        assert_eq!(s3.row_text(1), "Green");

        // 2. Dirty row tracking reports only modified rows after clear/take.
        term.clear_dirty_rows();
        assert!(term.dirty_rows().is_empty());
        term.feed_str("\x1b[4;1HRow4");
        assert_eq!(term.snapshot(false).dirty_rows(), vec![3]);
        assert_eq!(term.take_dirty_rows(), vec![3]);
        assert!(term.dirty_rows().is_empty());

        // 3. Flat page-arena ScrollbackRing invariants across edge capacities (0, 1, 3, 64, 65, 200).
        for cap in [0usize, 1, 3, 64, 65, 200] {
            let mut ring = ScrollbackRing::new(cap);
            let mut expected = VecDeque::<u32>::new();
            for n in 0u32..250 {
                let mut row = GridRow::new(8, Cell::EMPTY);
                row.cells[0].codepoint = 'A' as u32 + (n % 26);
                row.cells[1].codepoint = n;
                ring.push_row(&row);
                if cap == 0 {
                    assert!(ring.is_empty());
                } else {
                    if expected.len() == cap {
                        expected.pop_front();
                    }
                    expected.push_back(n);
                    assert_eq!(ring.len(), expected.len());
                    assert_eq!(
                        ring.get(0).unwrap().cell(1).unwrap().codepoint,
                        *expected.front().unwrap()
                    );
                    assert_eq!(
                        ring.get(ring.len() - 1).unwrap().cell(1).unwrap().codepoint,
                        *expected.back().unwrap()
                    );
                    // Unwrapped rows trim trailing Cell::EMPTY cells in the flat page arena
                    // while preserving logical column width on materialization.
                    let expected_stored = if n == 0 { 1 } else { 2 };
                    assert_eq!(
                        ring.get(ring.len() - 1).unwrap().cells.len(),
                        expected_stored
                    );
                    assert_eq!(ring.get(ring.len() - 1).unwrap().logical_cols, 8);
                }
            }
            if cap > 0 {
                assert_eq!(ring.total_evicted(), 250usize.saturating_sub(cap));
                assert!(ring.stored_cell_count() <= (cap + 64) * 2);
                let last_expected = expected.pop_back().unwrap();
                let popped = ring.pop_last().unwrap();
                assert_eq!(popped.cells.len(), 8);
                assert_eq!(popped.cells[1].codepoint, last_expected);
                assert_eq!(ring.len(), expected.len());
                for (i, &val) in expected.iter().enumerate() {
                    assert_eq!(ring.get(i).unwrap().cell(1).unwrap().codepoint, val);
                }
                ring.clear();
                assert!(ring.is_empty());
                assert_eq!(ring.page_count(), 0);
                assert_eq!(ring.stored_cell_count(), 0);
            }
        }
    }

    #[test]
    fn cow_tables_do_not_clone_when_reusing_interned_styles_and_hyperlinks() {
        let mut term = Terminal::new(40, 6, 100);
        term.feed_str("\x1b[38;2;255;0;0;48;2;10;20;30mRed\x1b]8;;https://example.com\x07Link\x1b]8;;\x07\x1b[0m\r\n");
        let s1 = term.snapshot(false);

        // Switching back to already-interned styles and hyperlinks while `s1` is alive must
        // keep the same Arc allocations without triggering CoW clones.
        term.feed_str("\x1b[38;2;255;0;0;48;2;10;20;30mAgain\x1b]8;;https://example.com\x07Same\x1b]8;;\x07\x1b[0m");
        let s2 = term.snapshot(false);
        assert!(Arc::ptr_eq(&s1.styles, &s2.styles));
        assert!(Arc::ptr_eq(&s1.hyperlinks, &s2.hyperlinks));

        // Verify styled_runs groups plain cells, separates hyperlinks, and skips wide spacers.
        let runs = s2.styled_runs_for_row(1, None, None);
        assert!(
            runs.iter()
                .any(|r| r.text == "Again" && r.hyperlink.is_none())
        );
        assert!(runs.iter().any(|r| r.text == "Same"
            && r.hyperlink.as_ref().map(|h| h.uri.as_str()) == Some("https://example.com")));
    }

    #[test]
    fn vertical_only_resize_fast_path_preserves_scrollback_and_cursor() {
        let mut term = Terminal::new(20, 4, 100);
        for i in 0..8 {
            if i > 0 {
                term.feed_str("\r\n");
            }
            term.feed_str(&format!("line-{i}"));
        }
        // Scrollback: line-0..3, viewport: line-4..7, cursor at row 3.
        assert_eq!(term.primary_screen.scrollback.len(), 4);
        assert_eq!(term.primary_screen.cursor.row, 3);
        assert_eq!(term.snapshot(false).row_text(0), "line-4");
        assert_eq!(term.snapshot(false).row_text(3), "line-7");

        // Shrink vertically (cols unchanged): pushes top viewport rows into scrollback.
        term.resize(20, 2, 0, 0);
        assert_eq!(term.primary_screen.scrollback.len(), 6);
        assert_eq!(term.primary_screen.cursor.row, 1);
        assert_eq!(term.snapshot(false).row_text(0), "line-6");
        assert_eq!(term.snapshot(false).row_text(1), "line-7");

        // Grow vertically beyond total lines: pulls all scrollback back into viewport + pads.
        term.resize(20, 10, 0, 0);
        assert_eq!(term.primary_screen.scrollback.len(), 0);
        assert_eq!(term.primary_screen.cursor.row, 7);
        assert_eq!(term.snapshot(false).row_text(0), "line-0");
        assert_eq!(term.snapshot(false).row_text(7), "line-7");
        assert_eq!(term.snapshot(false).row_text(9), "");
    }

    #[test]
    fn take_snapshot_consumes_dirty_row_mask_atomically() {
        let mut term = Terminal::new(20, 4, 100);
        let first = term.take_snapshot(true);
        assert_eq!(first.dirty_row_mask(), vec![true, true, true, true]);
        assert!(term.dirty_rows().is_empty());

        term.feed_str("\x1b[3;1HRow3");
        let second = term.take_snapshot(true);
        assert_eq!(second.dirty_row_mask(), vec![false, false, true, false]);
        assert!(term.dirty_rows().is_empty());
    }
}
