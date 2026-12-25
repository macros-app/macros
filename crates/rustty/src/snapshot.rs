//! Immutable render snapshots, resolved cells, and style-batched horizontal runs.

use crate::cell::{Cell, CellFlags, GraphemeTable, Hyperlink, HyperlinkTable};
use crate::config::TerminalTheme;
use crate::grid::{CursorState, GridRow};
use crate::input::KittyKeyboardFlags;
use crate::kitty_graphics::KittyGraphicsStore;
use crate::modes::TerminalModes;
use crate::selection::TerminalSelection;
use crate::style::{
    ColorPalette, StyleFlags, StyleTable, TerminalColor, TerminalRgb, UnderlineStyle,
};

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
    /// Extracts the plain UTF-8 text of a viewport row (`0..rows`), trimming trailing spaces.
    pub fn row_text(&self, row: usize) -> String {
        self.lines
            .get(row)
            .map(|r| r.plain_text(None, &self.graphemes, true))
            .unwrap_or_default()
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

        let text = if cell.is_empty() || style.flags.contains(StyleFlags::INVISIBLE) {
            String::new()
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
