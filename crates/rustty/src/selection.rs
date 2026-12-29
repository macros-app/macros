//! Terminal selection spanning scrollback and viewport rows with soft-wrap-aware plain-text
//! extraction, word selection, and cell-half (`Side`) endpoint support.

use crate::cell::{CellFlags, GraphemeTable};
use crate::grid::ScreenBuffer;

/// Which horizontal half of a cell a pointer selection endpoint sits on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    #[default]
    Left,
    Right,
}

/// A point in the combined scrollback + viewport coordinate space (`line = 0` is oldest scrollback row).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GridPoint {
    pub line: usize,
    pub col: usize,
}

impl GridPoint {
    #[inline(always)]
    pub const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// Terminal selection mode (character stream, word, whole line, or rectangular block).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectionMode {
    #[default]
    Character,
    Word,
    Line,
    Block,
}

/// Active selection spanning scrollback and viewport rows with soft-wrap-aware plain-text extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: GridPoint,
    pub anchor_side: Side,
    pub head: GridPoint,
    pub head_side: Side,
    pub mode: SelectionMode,
}

impl TerminalSelection {
    /// Creates an inclusive cell-based selection (matching Swiftty's `TerminalSelection(anchor:head:)`).
    pub const fn new(anchor: GridPoint, head: GridPoint, mode: SelectionMode) -> Self {
        Self {
            anchor,
            anchor_side: Side::Left,
            head,
            head_side: Side::Right,
            mode,
        }
    }

    /// Creates a pointer-driven selection anchored at `(point, side)` (initially empty until dragged).
    pub const fn start_at(point: GridPoint, side: Side, mode: SelectionMode) -> Self {
        Self {
            anchor: point,
            anchor_side: side,
            head: point,
            head_side: side,
            mode,
        }
    }

    pub fn update(&mut self, point: GridPoint, side: Side) {
        self.head = point;
        self.head_side = side;
    }

    /// Returns the resolved inclusive `(start, end)` grid range taking `anchor_side`/`head_side`
    /// into account, or `None` if the selection is empty (e.g., single click with no drag).
    pub fn resolved_range(&self, cols: usize) -> Option<(GridPoint, GridPoint)> {
        if cols == 0 {
            return None;
        }
        let max_col = cols - 1;

        match self.mode {
            SelectionMode::Line => {
                let s = self.anchor.min(self.head);
                let e = self.anchor.max(self.head);
                Some((GridPoint::new(s.line, 0), GridPoint::new(e.line, max_col)))
            }
            SelectionMode::Word => {
                let s = self.anchor.min(self.head);
                let e = self.anchor.max(self.head);
                Some((
                    GridPoint::new(s.line, s.col.min(max_col)),
                    GridPoint::new(e.line, e.col.min(max_col)),
                ))
            }
            SelectionMode::Block => {
                if self.anchor == self.head && self.anchor_side == self.head_side {
                    return None;
                }
                let start_line = self.anchor.line.min(self.head.line);
                let end_line = self.anchor.line.max(self.head.line);
                let (left_col, left_side, right_col, right_side) = if self.anchor.col
                    < self.head.col
                    || (self.anchor.col == self.head.col && self.anchor_side == Side::Left)
                {
                    (
                        self.anchor.col,
                        self.anchor_side,
                        self.head.col,
                        self.head_side,
                    )
                } else {
                    (
                        self.head.col,
                        self.head_side,
                        self.anchor.col,
                        self.anchor_side,
                    )
                };
                let mut c0 = left_col;
                let mut c1 = right_col;
                if left_side == Side::Right {
                    c0 = c0.saturating_add(1);
                }
                if right_side == Side::Left {
                    c1 = c1.checked_sub(1)?;
                }
                if c0 > c1 || c0 > max_col {
                    return None;
                }
                Some((
                    GridPoint::new(start_line, c0),
                    GridPoint::new(end_line, c1.min(max_col)),
                ))
            }
            SelectionMode::Character => {
                if self.anchor == self.head && self.anchor_side == self.head_side {
                    return None;
                }
                let forward = self.anchor < self.head
                    || (self.anchor == self.head && self.anchor_side == Side::Left);
                let (mut s, s_side, mut e, e_side) = if forward {
                    (self.anchor, self.anchor_side, self.head, self.head_side)
                } else {
                    (self.head, self.head_side, self.anchor, self.anchor_side)
                };

                if s_side == Side::Right {
                    if s.col < max_col {
                        s.col += 1;
                    } else {
                        s.line += 1;
                        s.col = 0;
                    }
                }
                if e_side == Side::Left {
                    if e.col > 0 {
                        e.col -= 1;
                    } else {
                        e.line = e.line.checked_sub(1)?;
                        e.col = max_col;
                    }
                }

                if s > e {
                    return None;
                }
                s.col = s.col.min(max_col);
                e.col = e.col.min(max_col);
                Some((s, e))
            }
        }
    }

    pub fn start(&self) -> GridPoint {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> GridPoint {
        self.anchor.max(self.head)
    }

    pub fn contains(&self, line: usize, col: usize, cols: usize) -> bool {
        let Some((s, e)) = self.resolved_range(cols) else {
            return false;
        };
        if line < s.line || line > e.line {
            return false;
        }
        match self.mode {
            SelectionMode::Line => true,
            SelectionMode::Block => col >= s.col && col <= e.col,
            SelectionMode::Character | SelectionMode::Word => {
                if s.line == e.line {
                    col >= s.col && col <= e.col
                } else if line == s.line {
                    col >= s.col
                } else if line == e.line {
                    col <= e.col
                } else {
                    true
                }
            }
        }
    }

    /// Extracts selected plain text from `screen`, joining soft-wrapped lines seamlessly without
    /// bogus newlines.
    pub fn extract_text(&self, screen: &ScreenBuffer, graphemes: &GraphemeTable) -> String {
        let Some((s, e)) = self.resolved_range(screen.cols()) else {
            return String::new();
        };
        let mut result = String::new();

        for line_idx in s.line..=e.line {
            let Some(row) = screen.row_at_absolute_line(line_idx) else {
                continue;
            };
            if row.logical_cols == 0 {
                continue;
            }
            let (col_start, col_end_opt) = match self.mode {
                SelectionMode::Line => {
                    let end = if row.is_wrapped {
                        Some(row.logical_cols - 1)
                    } else {
                        row.trimmed_len().checked_sub(1)
                    };
                    (0, end)
                }
                SelectionMode::Block => (s.col, Some(e.col.min(row.logical_cols - 1))),
                SelectionMode::Character | SelectionMode::Word => {
                    let c0 = if line_idx == s.line { s.col } else { 0 };
                    let c1 = if line_idx == e.line {
                        Some(e.col.min(row.logical_cols - 1))
                    } else if row.is_wrapped {
                        Some(row.logical_cols - 1)
                    } else {
                        row.trimmed_len().checked_sub(1)
                    };
                    (c0, c1)
                }
            };

            if let Some(col_end) = col_end_opt
                && col_start <= col_end
                && col_start < row.logical_cols
            {
                let trim =
                    self.mode == SelectionMode::Block || !row.is_wrapped || line_idx == e.line;
                result.push_str(&row.plain_text(Some(col_start..=col_end), graphemes, trim));
            }

            if line_idx < e.line && (self.mode == SelectionMode::Block || !row.is_wrapped) {
                result.push('\n');
            }
        }
        result
    }

    /// Computes a word-bounded selection around `point` on `screen` (for double-click selection).
    pub fn word_selection(
        point: GridPoint,
        screen: &ScreenBuffer,
        graphemes: &GraphemeTable,
    ) -> Self {
        let Some(row) = screen.row_at_absolute_line(point.line) else {
            return Self::new(point, point, SelectionMode::Word);
        };
        if row.logical_cols == 0 {
            return Self::new(point, point, SelectionMode::Word);
        }
        let col = point.col.min(row.logical_cols - 1);

        let cell_class = |c: usize| -> u8 {
            let mut idx = c;
            if row.cell(idx).is_some_and(crate::cell::Cell::is_wide_spacer) && idx > 0 {
                idx -= 1;
            }
            let cell = row.cell(idx).unwrap_or(crate::cell::Cell::EMPTY);
            if cell.is_empty() {
                return 0;
            }
            let ch = if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                graphemes.get(cell.codepoint).chars().next().unwrap_or(' ')
            } else {
                char::from_u32(cell.codepoint).unwrap_or(' ')
            };
            if ch.is_whitespace() {
                0
            } else if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/') {
                1
            } else {
                2
            }
        };

        let target_class = cell_class(col);
        let mut start_col = col;
        while start_col > 0 && cell_class(start_col - 1) == target_class {
            start_col -= 1;
        }
        let mut end_col = col;
        while end_col + 1 < row.logical_cols && cell_class(end_col + 1) == target_class {
            end_col += 1;
        }
        Self::new(
            GridPoint::new(point.line, start_col),
            GridPoint::new(point.line, end_col),
            SelectionMode::Word,
        )
    }
}
