//! Immutable render snapshots, resolved cells, and style-batched horizontal runs.

use crate::cell::{Cell, CellFlags, GraphemeTable, Hyperlink, HyperlinkTable};
use crate::config::TerminalTheme;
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
    pub styles: StyleTable,
    pub palette: ColorPalette,
    pub theme: TerminalTheme,
    pub graphemes: GraphemeTable,
    pub scaled_runs: ScaledTextTable,
    pub hyperlinks: HyperlinkTable,
    pub graphics: KittyGraphicsStore,
    pub modes: TerminalModes,
    pub kitty_keyboard_flags: KittyKeyboardFlags,
    pub title: String,
    pub working_directory: Option<String>,
    pub is_alternate_screen: bool,
    pub generation: u64,
}

impl TerminalSnapshot {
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

        for (c, &raw) in grid_row.cells.iter().enumerate().take(col_count) {
            if raw.is_wide_spacer() {
                continue;
            }

            let selected = match (selection, absolute_line) {
                (Some(sel), Some(abs)) => sel.contains(abs, c, self.cols),
                _ => false,
            };

            let resolved = self.resolve_cell(raw, c, selected);
            let force_split = resolved.width > 1 || raw.flags.contains(CellFlags::HAS_GRAPHEME);

            if !force_split
                && let Some(run) = current.as_mut()
                && run.foreground == resolved.foreground
                && run.background == resolved.background
                && run.underline_color == resolved.underline_color
                && run.underline_style == resolved.underline_style
                && run.flags == resolved.flags
                && run.hyperlink == resolved.hyperlink
                && run.is_selected == selected
                && run.is_blank == resolved.is_empty
            {
                if resolved.is_empty {
                    run.text.push(' ');
                } else {
                    run.text.push_str(&resolved.text);
                }
                run.cell_span += resolved.width;
                continue;
            }

            if let Some(done) = current.take() {
                runs.push(done);
            }

            let next_run = StyledRun {
                start_col: c,
                cell_span: resolved.width,
                text: if resolved.is_empty {
                    " ".to_string()
                } else {
                    resolved.text
                },
                foreground: resolved.foreground,
                background: resolved.background,
                underline_color: resolved.underline_color,
                underline_style: resolved.underline_style,
                flags: resolved.flags,
                hyperlink: resolved.hyperlink,
                is_selected: selected,
                is_blank: resolved.is_empty,
            };

            if force_split {
                runs.push(next_run);
            } else {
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

    fn resolve_cell(&self, cell: Cell, col: usize, is_selected: bool) -> ResolvedCell {
        let style = self.styles.get(cell.style_id);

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

        if style.flags.contains(StyleFlags::INVERSE) {
            std::mem::swap(&mut fg_rgb, &mut bg_rgb);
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

        let text = if cell.is_empty()
            || cell.is_scaled_spacer()
            || style.flags.contains(StyleFlags::INVISIBLE)
        {
            String::new()
        } else if cell.is_scaled_lead() {
            self.scaled_runs
                .get(cell.codepoint)
                .map(|r| r.text.clone())
                .unwrap_or_default()
        } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            self.graphemes.get(cell.codepoint).to_string()
        } else if let Some(ch) = char::from_u32(cell.codepoint) {
            ch.to_string()
        } else {
            String::new()
        };

        let hyperlink = if cell.hyperlink_id != 0 {
            self.hyperlinks.get(cell.hyperlink_id).cloned()
        } else {
            None
        };

        let is_empty = text.is_empty();
        ResolvedCell {
            col,
            text,
            width: if cell.is_wide() { 2 } else { 1 },
            foreground: fg_rgb,
            background: bg_rgb,
            underline_color: ul_rgb,
            underline_style: style.underline_style,
            flags: style.flags,
            hyperlink,
            is_empty,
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
