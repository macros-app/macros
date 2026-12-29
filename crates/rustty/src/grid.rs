//! Terminal screen buffer, O(1) ring-buffer scrollback, cursor state, and soft-wrap line reflow.

use std::collections::VecDeque;

use crate::cell::{Cell, CellFlags, GraphemeTable};
use crate::style::CellStyle;

/// Number of scrollback rows stored per contiguous page in [`ScrollbackRing`].
const SCROLLBACK_PAGE_ROWS: usize = 64;

/// Kind of semantic shell prompt reported via `OSC 133;A;k=<kind>` (FinalTerm / Ghostty / Kitty).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PromptKind {
    /// `k=i` (default): primary/initial interactive prompt.
    #[default]
    Initial = 0,
    /// `k=c`: continuation prompt (multiline input).
    Continuation = 1,
    /// `k=s`: secondary prompt (e.g. PS2).
    Secondary = 2,
    /// `k=r`: right-aligned prompt (RPROMPT).
    Right = 3,
}

/// Semantic shell integration prompt marker emitted via FinalTerm / Ghostty `OSC 133`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptMark {
    /// `OSC 133;A`
    PromptStart,
    /// `OSC 133;B`
    CommandStart,
    /// `OSC 133;C`
    CommandExecuted,
    /// `OSC 133;D[;exit]`
    CommandFinished { exit_code: Option<i32> },
}

/// DEC VT100 line-size attribute (`DECSWL` / `DECDWL` / `DECDHL`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LineSize {
    /// `ESC # 5` (`DECSWL`): normal single-width, single-height line.
    #[default]
    Single = 0,
    /// `ESC # 6` (`DECDWL`): double-width, single-height line (effective columns = `cols / 2`).
    DoubleWidth = 1,
    /// `ESC # 3` (`DECDHL` top): top half of a double-width, double-height line.
    DoubleHeightTop = 2,
    /// `ESC # 4` (`DECDHL` bottom): bottom half of a double-width, double-height line.
    DoubleHeightBottom = 3,
}

impl LineSize {
    #[inline(always)]
    pub const fn is_double_width(self) -> bool {
        !matches!(self, Self::Single)
    }
}

/// A single row in the terminal grid or scrollback ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridRow {
    pub cells: Vec<Cell>,
    /// `true` if this row soft-wrapped onto the next row (used for reflow on resize & copy).
    pub is_wrapped: bool,
    /// Dirty flag consumed by renderers for incremental damage-rect redraws.
    pub dirty: bool,
    /// DEC VT100 line-size attribute (`DECSWL` / `DECDWL` / `DECDHL`).
    pub line_size: LineSize,
    /// Optional OSC 133 shell integration mark on this row.
    pub prompt_mark: Option<PromptMark>,
    /// Semantic prompt kind from `OSC 133;A;k=i|c|s|r`.
    pub prompt_kind: PromptKind,
    /// Exit code of the command launched from this prompt row (attached on `OSC 133;D;<code>`).
    pub command_exit_code: Option<i32>,
    /// `true` if `OSC 133;C` (command execution start) fired on this row.
    pub command_executed: bool,
    /// Column where editable shell input begins on this row (`OSC 133;B`).
    pub command_start_col: Option<usize>,
}

impl GridRow {
    pub fn new(cols: usize, fill: Cell) -> Self {
        Self {
            cells: vec![fill; cols.max(1)],
            is_wrapped: false,
            dirty: true,
            line_size: LineSize::Single,
            prompt_mark: None,
            prompt_kind: PromptKind::Initial,
            command_exit_code: None,
            command_executed: false,
            command_start_col: None,
        }
    }

    pub fn from_cells(cells: Vec<Cell>, is_wrapped: bool, prompt_mark: Option<PromptMark>) -> Self {
        Self {
            cells,
            is_wrapped,
            dirty: true,
            line_size: LineSize::Single,
            prompt_mark,
            prompt_kind: PromptKind::Initial,
            command_exit_code: None,
            command_executed: false,
            command_start_col: None,
        }
    }

    pub fn clear(&mut self, fill: Cell) {
        self.cells.fill(fill);
        self.is_wrapped = false;
        self.dirty = true;
        self.line_size = LineSize::Single;
        self.prompt_mark = None;
        self.prompt_kind = PromptKind::Initial;
        self.command_exit_code = None;
        self.command_executed = false;
        self.command_start_col = None;
    }

    /// Number of usable logical columns on this row (`cols / 2` for double-width/height lines).
    #[inline(always)]
    pub fn effective_cols(&self) -> usize {
        if self.line_size.is_double_width() {
            (self.cells.len() / 2).max(1)
        } else {
            self.cells.len()
        }
    }

    /// Borrows this viewport row as a zero-copy [`RowRef`].
    #[inline(always)]
    pub fn as_row_ref(&self) -> RowRef<'_> {
        RowRef {
            cells: &self.cells,
            logical_cols: self.cells.len(),
            is_wrapped: self.is_wrapped,
            dirty: self.dirty,
            line_size: self.line_size,
            prompt_mark: self.prompt_mark,
            prompt_kind: self.prompt_kind,
            command_exit_code: self.command_exit_code,
            command_executed: self.command_executed,
            command_start_col: self.command_start_col,
        }
    }

    /// Borrows this viewport row mutably as a zero-copy [`RowRefMut`].
    #[inline(always)]
    pub fn as_row_ref_mut(&mut self) -> RowRefMut<'_> {
        RowRefMut {
            cells: &mut self.cells,
            is_wrapped: &mut self.is_wrapped,
            dirty: &mut self.dirty,
            line_size: &mut self.line_size,
            prompt_mark: &mut self.prompt_mark,
            prompt_kind: &mut self.prompt_kind,
            command_exit_code: &mut self.command_exit_code,
            command_executed: &mut self.command_executed,
            command_start_col: &mut self.command_start_col,
        }
    }

    /// Repairs any wide-character pairs split across `[left..=right]` horizontal edit edges.
    pub(crate) fn repair_wide_edges(&mut self, left: usize, right: usize, fill: Cell) {
        let cols = self.cells.len();
        if left > 0 && left < cols && self.cells[left - 1].is_wide() {
            self.cells[left - 1] = fill;
        }
        if left < cols && self.cells[left].is_wide_spacer() {
            self.cells[left] = fill;
        }
        if right < cols && self.cells[right].is_wide() {
            self.cells[right] = fill;
        }
        if right + 1 < cols && self.cells[right + 1].is_wide_spacer() {
            self.cells[right + 1] = fill;
        }
    }

    /// Returns the number of cells excluding trailing empty cells.
    pub fn trimmed_len(&self) -> usize {
        let mut end = self.cells.len();
        while end > 0 && self.cells[end - 1].is_empty() {
            end -= 1;
        }
        end
    }

    /// Extracts plain UTF-8 text from this row (or an inclusive sub-range of columns), combining
    /// [`GraphemeTable`] clusters and skipping wide-character trailing spacers.
    pub fn plain_text(
        &self,
        col_range: Option<std::ops::RangeInclusive<usize>>,
        graphemes: &GraphemeTable,
        trim_trailing_spaces: bool,
    ) -> String {
        self.as_row_ref()
            .plain_text(col_range, graphemes, trim_trailing_spaces)
    }

    /// Extracts plain UTF-8 text from this row alongside a `char_idx -> grid_col` table
    /// so wide characters (2 grid columns, 1 char) map accurately to grid column offsets.
    pub fn plain_text_with_cols(&self, graphemes: &GraphemeTable) -> (String, Vec<usize>) {
        self.as_row_ref().plain_text_with_cols(graphemes)
    }
}

/// Zero-copy borrowed view of a terminal row backed either by a contiguous [`ScrollbackRing`]
/// page arena or a live viewport [`GridRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRef<'a> {
    /// Stored cells for this row (trailing [`Cell::EMPTY`] cells may be elided on unwrapped
    /// scrollback rows; use [`Self::cell`] for full `0..logical_cols` access).
    pub cells: &'a [Cell],
    /// Logical column width of this row.
    pub logical_cols: usize,
    pub is_wrapped: bool,
    pub dirty: bool,
    pub line_size: LineSize,
    pub prompt_mark: Option<PromptMark>,
    pub prompt_kind: PromptKind,
    pub command_exit_code: Option<i32>,
    pub command_executed: bool,
    pub command_start_col: Option<usize>,
}

impl RowRef<'_> {
    /// Returns the cell at `col` (`0..logical_cols`), synthesizing [`Cell::EMPTY`] for elided
    /// trailing default-empty cells.
    #[inline(always)]
    pub fn cell(&self, col: usize) -> Option<Cell> {
        if col >= self.logical_cols {
            return None;
        }
        Some(self.cells.get(col).copied().unwrap_or(Cell::EMPTY))
    }

    /// Returns the number of cells excluding trailing empty cells.
    #[inline]
    pub fn trimmed_len(&self) -> usize {
        let mut end = self.cells.len();
        while end > 0 && self.cells[end - 1].is_empty() {
            end -= 1;
        }
        end
    }

    /// Materializes a standalone owned [`GridRow`] padded to `logical_cols`.
    pub fn to_grid_row(&self) -> GridRow {
        let target = self.logical_cols.max(self.cells.len());
        let mut cells = Vec::with_capacity(target);
        cells.extend_from_slice(self.cells);
        cells.resize(target, Cell::EMPTY);
        GridRow {
            cells,
            is_wrapped: self.is_wrapped,
            dirty: self.dirty,
            line_size: self.line_size,
            prompt_mark: self.prompt_mark,
            prompt_kind: self.prompt_kind,
            command_exit_code: self.command_exit_code,
            command_executed: self.command_executed,
            command_start_col: self.command_start_col,
        }
    }

    /// Extracts plain UTF-8 text from this row (or an inclusive sub-range of columns), combining
    /// [`GraphemeTable`] clusters and skipping wide-character trailing spacers.
    pub fn plain_text(
        &self,
        col_range: Option<std::ops::RangeInclusive<usize>>,
        graphemes: &GraphemeTable,
        trim_trailing_spaces: bool,
    ) -> String {
        if self.logical_cols == 0 {
            return String::new();
        }
        let (lo, hi) = match col_range {
            Some(range) => {
                let lo = *range.start();
                let hi = (*range.end()).min(self.logical_cols - 1);
                if lo > hi || lo >= self.logical_cols {
                    return String::new();
                }
                (lo, hi)
            }
            None => {
                let len = self.trimmed_len();
                if len == 0 {
                    return String::new();
                }
                (0, len - 1)
            }
        };

        let mut out = String::with_capacity(hi - lo + 1);
        for c in lo..=hi {
            let cell = self.cells.get(c).copied().unwrap_or(Cell::EMPTY);
            if cell.is_wide_spacer() || cell.is_scaled_spacer() || cell.is_scaled_lead() {
                continue;
            }
            if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                out.push_str(graphemes.get(cell.codepoint));
            } else if cell.codepoint == 0 {
                out.push(' ');
            } else if let Some(ch) = char::from_u32(cell.codepoint) {
                out.push(ch);
            }
        }
        if trim_trailing_spaces {
            while out.ends_with(' ') {
                out.pop();
            }
        }
        out
    }

    /// Extracts plain UTF-8 text from this row alongside a `char_idx -> grid_col` table
    /// so wide characters (2 grid columns, 1 char) map accurately to grid column offsets.
    pub fn plain_text_with_cols(&self, graphemes: &GraphemeTable) -> (String, Vec<usize>) {
        let len = self.trimmed_len();
        if len == 0 {
            return (String::new(), Vec::new());
        }
        let mut out = String::with_capacity(len);
        let mut cols = Vec::with_capacity(len);
        for (col, &cell) in self.cells.iter().enumerate().take(len) {
            if cell.flags.contains(CellFlags::WIDE_SPACER)
                || cell.is_scaled_spacer()
                || cell.is_scaled_lead()
            {
                continue;
            }
            if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                let cluster = graphemes.get(cell.codepoint);
                if !cluster.is_empty() {
                    for ch in cluster.chars() {
                        out.push(ch);
                        cols.push(col);
                    }
                    continue;
                }
            }
            let ch = char::from_u32(cell.codepoint).unwrap_or(' ');
            out.push(if ch == '\0' { ' ' } else { ch });
            cols.push(col);
        }
        (out, cols)
    }
}

/// Zero-copy mutable view of a terminal row backed either by a [`ScrollbackRing`] page or a live
/// viewport [`GridRow`].
#[derive(Debug)]
pub struct RowRefMut<'a> {
    pub cells: &'a mut [Cell],
    pub is_wrapped: &'a mut bool,
    pub dirty: &'a mut bool,
    pub line_size: &'a mut LineSize,
    pub prompt_mark: &'a mut Option<PromptMark>,
    pub prompt_kind: &'a mut PromptKind,
    pub command_exit_code: &'a mut Option<i32>,
    pub command_executed: &'a mut bool,
    pub command_start_col: &'a mut Option<usize>,
}

/// Compact per-row metadata header stored alongside a contiguous cell arena inside [`ScrollbackPage`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RowMeta {
    cell_offset: u32,
    cell_len: u16,
    logical_cols: u16,
    line_size: LineSize,
    is_wrapped: bool,
    dirty: bool,
    prompt_mark: Option<PromptMark>,
    prompt_kind: PromptKind,
    command_exit_code: Option<i32>,
    command_executed: bool,
    command_start_col: Option<usize>,
}

/// Contiguous page arena storing up to `SCROLLBACK_PAGE_ROWS` scrollback rows in a single flat
/// `Vec<Cell>` allocation (eliminating per-row heap allocations and enabling sequential cache
/// streaming during search, reflow, and table compaction).
#[derive(Debug, Clone)]
struct ScrollbackPage {
    cells: Vec<Cell>,
    meta: Vec<RowMeta>,
}

impl ScrollbackPage {
    fn with_capacity(row_cap: usize, cols_hint: usize) -> Self {
        Self {
            cells: Vec::with_capacity(row_cap.saturating_mul(cols_hint.min(128))),
            meta: Vec::with_capacity(row_cap),
        }
    }

    fn clear(&mut self) {
        self.cells.clear();
        self.meta.clear();
    }

    fn push_row(&mut self, row: &GridRow) {
        let logical_cols = row.cells.len();
        // Trim trailing default-empty cells on unwrapped rows to save scrollback memory while
        // preserving BCE non-default backgrounds and full wrapped-row spans.
        let stored_len = if row.is_wrapped {
            logical_cols
        } else {
            let mut end = logical_cols;
            while end > 0 && row.cells[end - 1] == Cell::EMPTY {
                end -= 1;
            }
            end
        };
        let stored_len = stored_len.min(u16::MAX as usize);
        let cell_offset = self.cells.len() as u32;
        if stored_len > 0 {
            self.cells.extend_from_slice(&row.cells[..stored_len]);
        }
        self.meta.push(RowMeta {
            cell_offset,
            cell_len: stored_len as u16,
            logical_cols: logical_cols.min(u16::MAX as usize) as u16,
            line_size: row.line_size,
            is_wrapped: row.is_wrapped,
            dirty: row.dirty,
            prompt_mark: row.prompt_mark,
            prompt_kind: row.prompt_kind,
            command_exit_code: row.command_exit_code,
            command_executed: row.command_executed,
            command_start_col: row.command_start_col,
        });
    }

    #[inline(always)]
    fn row_ref(&self, slot: usize) -> Option<RowRef<'_>> {
        let m = self.meta.get(slot)?;
        let start = m.cell_offset as usize;
        let end = start + m.cell_len as usize;
        Some(RowRef {
            cells: &self.cells[start..end],
            logical_cols: m.logical_cols as usize,
            is_wrapped: m.is_wrapped,
            dirty: m.dirty,
            line_size: m.line_size,
            prompt_mark: m.prompt_mark,
            prompt_kind: m.prompt_kind,
            command_exit_code: m.command_exit_code,
            command_executed: m.command_executed,
            command_start_col: m.command_start_col,
        })
    }

    #[inline(always)]
    fn row_ref_mut(&mut self, slot: usize) -> Option<RowRefMut<'_>> {
        let m = self.meta.get_mut(slot)?;
        let start = m.cell_offset as usize;
        let end = start + m.cell_len as usize;
        Some(RowRefMut {
            cells: &mut self.cells[start..end],
            is_wrapped: &mut m.is_wrapped,
            dirty: &mut m.dirty,
            line_size: &mut m.line_size,
            prompt_mark: &mut m.prompt_mark,
            prompt_kind: &mut m.prompt_kind,
            command_exit_code: &mut m.command_exit_code,
            command_executed: &mut m.command_executed,
            command_start_col: &mut m.command_start_col,
        })
    }

    fn pop_row(&mut self) -> Option<GridRow> {
        let m = self.meta.pop()?;
        let start = m.cell_offset as usize;
        let end = start + m.cell_len as usize;
        let target = (m.logical_cols as usize).max(m.cell_len as usize);
        let mut cells = Vec::with_capacity(target);
        cells.extend_from_slice(&self.cells[start..end]);
        cells.resize(target, Cell::EMPTY);
        self.cells.truncate(start);
        Some(GridRow {
            cells,
            is_wrapped: m.is_wrapped,
            dirty: m.dirty,
            line_size: m.line_size,
            prompt_mark: m.prompt_mark,
            prompt_kind: m.prompt_kind,
            command_exit_code: m.command_exit_code,
            command_executed: m.command_executed,
            command_start_col: m.command_start_col,
        })
    }
}

/// O(1) flat page-arena circular ring buffer storing terminal scrollback history with bounded memory.
///
/// Each page stores up to `64` rows in a single contiguous `Vec<Cell>` arena alongside a compact
/// `Vec<RowMeta>`, eliminating per-row heap allocations, trimming trailing default-empty cells on
/// unwrapped rows, and recycling evicted pages without hitting the allocator at steady state.
#[derive(Debug, Clone)]
pub struct ScrollbackRing {
    pages: VecDeque<ScrollbackPage>,
    /// Index of the first live row inside `pages.front()` (`0..SCROLLBACK_PAGE_ROWS`).
    head_offset: usize,
    count: usize,
    capacity: usize,
    total_evicted: usize,
    /// Single cached empty page reused when rotating pages at capacity.
    free_page: Option<ScrollbackPage>,
}

impl PartialEq for ScrollbackRing {
    fn eq(&self, other: &Self) -> bool {
        if self.count != other.count
            || self.capacity != other.capacity
            || self.total_evicted != other.total_evicted
        {
            return false;
        }
        for i in 0..self.count {
            if self.get(i) != other.get(i) {
                return false;
            }
        }
        true
    }
}

impl Eq for ScrollbackRing {}

impl ScrollbackRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            pages: VecDeque::new(),
            head_offset: 0,
            count: 0,
            capacity,
            total_evicted: 0,
            free_page: None,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total number of oldest scrollback rows evicted since creation/clear.
    #[inline(always)]
    pub fn total_evicted(&self) -> usize {
        self.total_evicted
    }

    /// Number of currently allocated scrollback pages.
    #[inline(always)]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Total number of [`Cell`]s currently stored across all live scrollback page arenas.
    pub fn stored_cell_count(&self) -> usize {
        self.pages.iter().map(|p| p.cells.len()).sum()
    }

    /// Pushes a row scrolled off the top of the viewport into the contiguous page arena in O(1)
    /// time without taking ownership of `row`'s `Vec<Cell>` buffer.
    pub fn push_row(&mut self, row: &GridRow) {
        if self.capacity == 0 {
            return;
        }
        if self.count >= self.capacity
            && let Some(front) = self.pages.front()
        {
            let front_len = front.meta.len();
            self.head_offset += 1;
            self.count -= 1;
            self.total_evicted = self.total_evicted.saturating_add(1);
            if self.head_offset >= front_len {
                if let Some(mut old_page) = self.pages.pop_front() {
                    old_page.clear();
                    if self.free_page.is_none() {
                        self.free_page = Some(old_page);
                    }
                }
                self.head_offset = 0;
            }
        }

        let need_new_page = self
            .pages
            .back()
            .is_none_or(|p| p.meta.len() >= SCROLLBACK_PAGE_ROWS);
        if need_new_page {
            let mut page = self.free_page.take().unwrap_or_else(|| {
                ScrollbackPage::with_capacity(
                    SCROLLBACK_PAGE_ROWS.min(self.capacity),
                    row.cells.len(),
                )
            });
            page.clear();
            page.push_row(row);
            self.pages.push_back(page);
        } else if let Some(back) = self.pages.back_mut() {
            back.push_row(row);
        }
        self.count += 1;
    }

    /// Pushes an owned row into the scrollback ring in O(1) time.
    pub fn push(&mut self, row: GridRow) {
        self.push_row(&row);
    }

    /// Pops the most recently pushed scrollback row, materializing it as an owned [`GridRow`].
    pub fn pop_last(&mut self) -> Option<GridRow> {
        if self.count == 0 {
            return None;
        }
        let row = self.pages.back_mut()?.pop_row()?;
        self.count -= 1;
        if self.count == 0 {
            self.pages.clear();
            self.head_offset = 0;
        } else if self.pages.back().is_some_and(|p| p.meta.is_empty()) {
            self.pages.pop_back();
        }
        Some(row)
    }

    pub fn clear(&mut self) {
        self.pages.clear();
        self.free_page = None;
        self.head_offset = 0;
        self.count = 0;
    }

    /// Logical index `0` is the oldest scrollback row; `len() - 1` is the newest row right above
    /// the live viewport. Returns a zero-copy [`RowRef`] into the page arena.
    #[inline(always)]
    pub fn get(&self, index: usize) -> Option<RowRef<'_>> {
        if index >= self.count {
            return None;
        }
        let abs = self.head_offset + index;
        let page_idx = abs / SCROLLBACK_PAGE_ROWS;
        let slot = abs % SCROLLBACK_PAGE_ROWS;
        self.pages.get(page_idx)?.row_ref(slot)
    }

    /// Mutable zero-copy view of scrollback row `index`.
    #[inline(always)]
    pub fn get_mut(&mut self, index: usize) -> Option<RowRefMut<'_>> {
        if index >= self.count {
            return None;
        }
        let abs = self.head_offset + index;
        let page_idx = abs / SCROLLBACK_PAGE_ROWS;
        let slot = abs % SCROLLBACK_PAGE_ROWS;
        self.pages.get_mut(page_idx)?.row_ref_mut(slot)
    }

    /// Materializes all live scrollback rows as owned [`GridRow`]s in chronological order.
    pub fn all_rows(&self) -> Vec<GridRow> {
        let mut out = Vec::with_capacity(self.count);
        for (p_idx, page) in self.pages.iter().enumerate() {
            let start = if p_idx == 0 { self.head_offset } else { 0 };
            for slot in start..page.meta.len() {
                if let Some(r) = page.row_ref(slot) {
                    out.push(r.to_grid_row());
                }
            }
        }
        out
    }

    /// Streams over every live contiguous cell slice across all scrollback pages in chronological
    /// order (one contiguous slice per page, zero per-row pointer chasing).
    pub fn for_each_cells_mut(&mut self, mut f: impl FnMut(&mut [Cell])) {
        for (p_idx, page) in self.pages.iter_mut().enumerate() {
            let start_slot = if p_idx == 0 { self.head_offset } else { 0 };
            let Some(first_meta) = page.meta.get(start_slot) else {
                continue;
            };
            let start_cell = first_meta.cell_offset as usize;
            if start_cell < page.cells.len() {
                f(&mut page.cells[start_cell..]);
            }
        }
    }
}

/// Active G0–G3 character set designation (VT100 / VT220).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Charset {
    #[default]
    Ascii,
    /// DEC Special Character and Line Drawing Set (`ESC ( 0`).
    DecSpecialGraphics,
    /// UK National Replacement Character Set (`ESC ( A`, maps `#` to `£`).
    Uk,
}

impl Charset {
    /// Translates an ASCII printable character through this character set.
    #[inline(always)]
    pub const fn map(self, ch: char) -> char {
        match self {
            Self::Ascii => ch,
            Self::Uk => {
                if ch == '#' {
                    '£'
                } else {
                    ch
                }
            }
            Self::DecSpecialGraphics => match ch {
                '_' => ' ',
                '`' => '◆',
                'a' => '▒',
                'b' => '␉',
                'c' => '␌',
                'd' => '␍',
                'e' => '␊',
                'f' => '°',
                'g' => '±',
                'h' => '␤',
                'i' => '␋',
                'j' => '┘',
                'k' => '┐',
                'l' => '┌',
                'm' => '└',
                'n' => '┼',
                'o' => '⎺',
                'p' => '⎻',
                'q' => '─',
                'r' => '⎼',
                's' => '⎽',
                't' => '├',
                'u' => '┤',
                'v' => '┴',
                'w' => '┬',
                'x' => '│',
                'y' => '≤',
                'z' => '≥',
                '{' => 'π',
                '|' => '≠',
                '}' => '£',
                '~' => '·',
                _ => ch,
            },
        }
    }
}

/// G0–G3 character set bank, active GL slot (`SO`/`SI`/`LS2`/`LS3`), and single shift (`SS2`/`SS3`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CharsetState {
    pub g: [Charset; 4],
    pub active: u8,
    pub single_shift: Option<u8>,
}

impl CharsetState {
    #[inline(always)]
    pub const fn is_plain_ascii(self) -> bool {
        self.single_shift.is_none() && matches!(self.g[(self.active & 3) as usize], Charset::Ascii)
    }

    #[inline(always)]
    pub fn map_char(&mut self, ch: char) -> char {
        let slot = self.single_shift.take().unwrap_or(self.active) & 3;
        self.g[slot as usize].map(ch)
    }
}

/// Terminal cursor visual shape (`DECSCUSR`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// Cursor position, active style, and pending-wrap state for a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorState {
    pub row: usize,
    pub col: usize,
    pub style: CellStyle,
    pub style_id: u32,
    pub pending_wrap: bool,
    pub shape: CursorShape,
    pub visible: bool,
    pub blinking: bool,
    pub hyperlink_id: u16,
    pub protected: bool,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            row: 0,
            col: 0,
            style: CellStyle::DEFAULT,
            style_id: 0,
            pending_wrap: false,
            shape: CursorShape::Block,
            visible: true,
            blinking: true,
            hyperlink_id: 0,
            protected: false,
        }
    }
}

/// Saved cursor snapshot for `DECSC` (`ESC 7`) / `DECRC` (`ESC 8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedCursor {
    pub row: usize,
    pub col: usize,
    pub style: CellStyle,
    pub pending_wrap: bool,
    pub origin_mode: bool,
    pub auto_wrap: bool,
    pub charsets: CharsetState,
}

/// Manages one terminal screen (primary screen with scrollback + reflow, or alternate screen
/// without scrollback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenBuffer {
    cols: usize,
    rows: usize,
    pub lines: Vec<GridRow>,
    pub scrollback: ScrollbackRing,
    pub cursor: CursorState,
    pub saved_cursor: Option<SavedCursor>,

    // Scrolling region margins (0-based, inclusive)
    pub scroll_top: usize,
    pub scroll_bottom: usize,
    pub scroll_left: usize,
    pub scroll_right: usize,

    pub is_alternate_screen: bool,
    pub full_dirty: bool,
}

impl ScreenBuffer {
    pub fn new(cols: usize, rows: usize, max_scrollback: usize, is_alternate_screen: bool) -> Self {
        let c = cols.max(1);
        let r = rows.max(1);
        let lines = (0..r).map(|_| GridRow::new(c, Cell::EMPTY)).collect();
        let scrollback = ScrollbackRing::new(if is_alternate_screen {
            0
        } else {
            max_scrollback
        });
        Self {
            cols: c,
            rows: r,
            lines,
            scrollback,
            cursor: CursorState::default(),
            saved_cursor: None,
            scroll_top: 0,
            scroll_bottom: r - 1,
            scroll_left: 0,
            scroll_right: c - 1,
            is_alternate_screen,
            full_dirty: true,
        }
    }

    #[inline(always)]
    pub fn cols(&self) -> usize {
        self.cols
    }

    #[inline(always)]
    pub fn rows(&self) -> usize {
        self.rows
    }

    #[inline(always)]
    pub fn total_lines(&self) -> usize {
        self.scrollback.len() + self.rows
    }

    /// Reads a row by absolute line index (`0..scrollback.len()` = history,
    /// `scrollback.len()..total_lines()` = live viewport) as a zero-copy [`RowRef`].
    pub fn row_at_absolute_line(&self, line: usize) -> Option<RowRef<'_>> {
        let sb = self.scrollback.len();
        if line < sb {
            self.scrollback.get(line)
        } else {
            self.lines.get(line - sb).map(GridRow::as_row_ref)
        }
    }

    /// Mutable zero-copy access to a row by absolute line index.
    pub fn row_at_absolute_line_mut(&mut self, line: usize) -> Option<RowRefMut<'_>> {
        let sb = self.scrollback.len();
        if line < sb {
            self.scrollback.get_mut(line)
        } else {
            self.lines.get_mut(line - sb).map(GridRow::as_row_ref_mut)
        }
    }

    pub fn mark_all_dirty(&mut self) {
        self.full_dirty = true;
        for row in &mut self.lines {
            row.dirty = true;
        }
    }

    pub fn clear_dirty_flags(&mut self) {
        self.full_dirty = false;
        for row in &mut self.lines {
            row.dirty = false;
        }
    }

    pub fn dirty_row_indices(&self) -> Vec<usize> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.dirty.then_some(i))
            .collect()
    }

    pub fn reset_margins(&mut self) {
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.scroll_left = 0;
        self.scroll_right = self.cols - 1;
    }

    /// Inclusive `(left, right)` horizontal bounds respecting `DECLRMM` left/right margin mode.
    #[inline(always)]
    pub fn horizontal_bounds(&self, left_right_margin_mode: bool) -> (usize, usize) {
        if left_right_margin_mode {
            (self.scroll_left, self.scroll_right)
        } else {
            (0, self.cols - 1)
        }
    }

    /// Inclusive `(top, bottom)` vertical bounds respecting `DECOM` origin mode.
    #[inline(always)]
    pub fn vertical_bounds(&self, origin_mode: bool) -> (usize, usize) {
        if origin_mode {
            (self.scroll_top, self.scroll_bottom)
        } else {
            (0, self.rows - 1)
        }
    }

    /// Scrolls the active scroll region up by `count` lines, pushing top lines into scrollback
    /// when scrolling the full primary screen. Returns the number of rows pushed into scrollback.
    pub fn scroll_up(&mut self, count: usize, fill: Cell) -> usize {
        let n = count.max(1);
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.clamp(top, self.rows - 1);
        let region_height = bottom - top + 1;
        let is_full_horizontal = self.scroll_left == 0 && self.scroll_right == self.cols - 1;
        let push_to_history = !self.is_alternate_screen && top == 0 && is_full_horizontal;
        let actual = n.min(region_height);
        let mut pushed = 0;

        if is_full_horizontal {
            if push_to_history && self.scrollback.capacity() > 0 {
                for i in 0..actual {
                    self.scrollback.push_row(&self.lines[top + i]);
                    pushed += 1;
                }
            }
            if actual < region_height {
                self.lines[top..=bottom].rotate_left(actual);
                for row in &mut self.lines[top..=(bottom - actual)] {
                    row.dirty = true;
                }
            }
            for row in &mut self.lines[(bottom + 1 - actual)..=bottom] {
                row.clear(fill);
                row.prompt_mark = None;
            }
        } else {
            let left = self.scroll_left.min(self.cols - 1);
            let right = self.scroll_right.clamp(left, self.cols - 1);
            if actual < region_height {
                for r in top..=(bottom - actual) {
                    for c in left..=right {
                        self.lines[r].cells[c] = self.lines[r + actual].cells[c];
                    }
                    self.lines[r].repair_wide_edges(left, right, fill);
                    self.lines[r].dirty = true;
                }
            }
            for row in &mut self.lines[(bottom + 1 - actual)..=bottom] {
                row.cells[left..=right].fill(fill);
                row.repair_wide_edges(left, right, fill);
                row.dirty = true;
            }
        }
        self.full_dirty = true;
        pushed
    }

    /// Scrolls the active scroll region down by `count` lines.
    pub fn scroll_down(&mut self, count: usize, fill: Cell) {
        let n = count.max(1);
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.clamp(top, self.rows - 1);
        let region_height = bottom - top + 1;
        let actual = n.min(region_height);
        let is_full_horizontal = self.scroll_left == 0 && self.scroll_right == self.cols - 1;

        if is_full_horizontal {
            if actual < region_height {
                self.lines[top..=bottom].rotate_right(actual);
                for row in &mut self.lines[(top + actual)..=bottom] {
                    row.dirty = true;
                }
            }
            for row in &mut self.lines[top..(top + actual)] {
                row.clear(fill);
                row.prompt_mark = None;
            }
        } else {
            let left = self.scroll_left.min(self.cols - 1);
            let right = self.scroll_right.clamp(left, self.cols - 1);
            if actual < region_height {
                for r in ((top + actual)..=bottom).rev() {
                    for c in left..=right {
                        self.lines[r].cells[c] = self.lines[r - actual].cells[c];
                    }
                    self.lines[r].repair_wide_edges(left, right, fill);
                    self.lines[r].dirty = true;
                }
            }
            for row in &mut self.lines[top..(top + actual)] {
                row.cells[left..=right].fill(fill);
                row.repair_wide_edges(left, right, fill);
                row.dirty = true;
            }
        }
        self.full_dirty = true;
    }

    /// Resizes the screen, performing **soft-wrap line reflow** on the primary screen while keeping
    /// the cursor anchored to its logical character position (just like Ghostty & Swiftty).
    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let target_cols = new_cols.max(1);
        let target_rows = new_rows.max(1);
        if target_cols == self.cols && target_rows == self.rows {
            return;
        }

        if self.is_alternate_screen {
            // Alternate screen (vim/htop/tmux) never reflows; clip or pad directly.
            let mut resized = Vec::with_capacity(target_rows);
            for r in 0..target_rows {
                if let Some(mut row) = self.lines.get(r).cloned() {
                    row.cells.resize(target_cols, Cell::EMPTY);
                    if row.line_size.is_double_width() {
                        let eff = row.effective_cols();
                        if eff < target_cols {
                            row.cells[eff..].fill(Cell::EMPTY);
                            if eff > 0 && row.cells[eff - 1].is_wide() {
                                row.cells[eff - 1] = Cell::EMPTY;
                            }
                        }
                    }
                    if let Some(last) = row.cells.last_mut()
                        && last.is_wide()
                    {
                        *last = Cell::EMPTY;
                    }
                    row.dirty = true;
                    resized.push(row);
                } else {
                    resized.push(GridRow::new(target_cols, Cell::EMPTY));
                }
            }
            self.lines = resized;
            self.cols = target_cols;
            self.rows = target_rows;
            self.cursor.row = self.cursor.row.min(target_rows - 1);
            self.cursor.col = self.cursor.col.min(target_cols - 1);
            self.cursor.pending_wrap = false;
            self.reset_margins();
            self.full_dirty = true;
            return;
        }

        if target_cols == self.cols {
            // Vertical-only primary screen resize: O(rows + |delta_rows|) without cloning or
            // reflowing scrollback history.
            let old_rows = self.rows;
            let cur_row = self.cursor.row.min(old_rows.saturating_sub(1));
            let mut last_sig = cur_row;
            for r in (cur_row..old_rows).rev() {
                if self.lines[r].trimmed_len() > 0 || self.lines[r].prompt_mark.is_some() {
                    last_sig = r;
                    break;
                }
            }
            let active_vp = last_sig + 1;

            if active_vp >= target_rows {
                let push_count = active_vp - target_rows;
                let mut old_lines = std::mem::take(&mut self.lines);
                old_lines.truncate(active_vp);
                let mut iter = old_lines.into_iter();
                for row in iter.by_ref().take(push_count) {
                    self.scrollback.push(row);
                }
                self.lines = iter.collect();
                self.cursor.row = cur_row.saturating_sub(push_count).min(target_rows - 1);
            } else {
                let pull_count = (target_rows - active_vp).min(self.scrollback.len());
                let mut pulled = Vec::with_capacity(pull_count);
                for _ in 0..pull_count {
                    if let Some(mut row) = self.scrollback.pop_last() {
                        if row.cells.len() != target_cols {
                            row.cells.resize(target_cols, Cell::EMPTY);
                        }
                        pulled.push(row);
                    }
                }
                pulled.reverse();
                let mut new_lines = Vec::with_capacity(target_rows);
                new_lines.extend(pulled);
                let mut old_lines = std::mem::take(&mut self.lines);
                old_lines.truncate(active_vp);
                new_lines.extend(old_lines);
                while new_lines.len() < target_rows {
                    new_lines.push(GridRow::new(target_cols, Cell::EMPTY));
                }
                self.lines = new_lines;
                self.cursor.row = (cur_row + pull_count).min(target_rows - 1);
            }

            for row in &mut self.lines {
                row.dirty = true;
            }
            self.rows = target_rows;
            self.cursor.col = self.cursor.col.min(target_cols - 1);
            self.cursor.pending_wrap = false;
            self.reset_margins();
            self.full_dirty = true;
            return;
        }

        // Primary screen: join soft-wrapped logical lines, track logical cursor offset, and reflow.
        let mut all_rows = self.scrollback.all_rows();
        let abs_cursor_row = self.scrollback.len() + self.cursor.row;
        let abs_cursor_col = self.cursor.col;
        all_rows.extend(std::mem::take(&mut self.lines));

        // Trim trailing completely empty rows below the cursor so resizing doesn't push blank rows
        // into scrollback.
        let mut last_significant = abs_cursor_row.min(all_rows.len().saturating_sub(1));
        for i in (last_significant..all_rows.len()).rev() {
            if all_rows[i].trimmed_len() > 0 || all_rows[i].prompt_mark.is_some() {
                last_significant = i;
                break;
            }
        }
        let active_input = &all_rows[..=last_significant];

        let mut reflowed: Vec<GridRow> = Vec::with_capacity(active_input.len());
        let mut new_abs_cursor_row = 0usize;
        let mut new_abs_cursor_col = 0usize;

        let mut idx = 0;
        while idx < active_input.len() {
            let first_row = &active_input[idx];
            let preserve_in_place = first_row.line_size != LineSize::Single
                || first_row
                    .cells
                    .iter()
                    .any(|c| c.is_scaled_lead() || c.is_scaled_spacer());
            if preserve_in_place {
                let mut row = first_row.clone();
                row.is_wrapped = false;
                row.cells.resize(target_cols, Cell::EMPTY);
                if row.line_size.is_double_width() {
                    let eff = row.effective_cols();
                    if eff < target_cols {
                        row.cells[eff..].fill(Cell::EMPTY);
                        if eff > 0 && row.cells[eff - 1].is_wide() {
                            row.cells[eff - 1] = Cell::EMPTY;
                        }
                    }
                }
                if let Some(last) = row.cells.last_mut()
                    && last.is_wide()
                {
                    *last = Cell::EMPTY;
                }
                row.dirty = true;
                if idx == abs_cursor_row {
                    new_abs_cursor_row = reflowed.len();
                    let max_col = row.effective_cols().saturating_sub(1);
                    new_abs_cursor_col = abs_cursor_col.min(max_col);
                }
                reflowed.push(row);
                idx += 1;
                continue;
            }

            let mut logical_cells: Vec<Cell> = Vec::new();
            let mut logical_mark = active_input[idx].prompt_mark;
            let mut logical_exit_code = active_input[idx].command_exit_code;
            let mut logical_executed = active_input[idx].command_executed;
            let mut cursor_logical_offset: Option<usize> = None;

            let mut line_end = idx;
            loop {
                let row = &active_input[line_end];
                let row_len = if row.is_wrapped {
                    row.cells.len()
                } else {
                    row.trimmed_len()
                };
                if line_end == abs_cursor_row {
                    cursor_logical_offset =
                        Some(logical_cells.len() + abs_cursor_col.min(row.cells.len()));
                }
                if row_len > 0 {
                    logical_cells.extend_from_slice(&row.cells[..row_len]);
                }
                let next_is_special = active_input.get(line_end + 1).is_some_and(|next| {
                    next.line_size != LineSize::Single
                        || next
                            .cells
                            .iter()
                            .any(|c| c.is_scaled_lead() || c.is_scaled_spacer())
                });
                if !row.is_wrapped || line_end + 1 >= active_input.len() || next_is_special {
                    break;
                }
                line_end += 1;
            }

            if logical_cells.is_empty() {
                if cursor_logical_offset.is_some() {
                    new_abs_cursor_row = reflowed.len();
                    new_abs_cursor_col = abs_cursor_col.min(target_cols - 1);
                }
                let mut empty_row = GridRow::new(target_cols, Cell::EMPTY);
                empty_row.prompt_mark = logical_mark;
                empty_row.command_exit_code = logical_exit_code;
                empty_row.command_executed = logical_executed;
                reflowed.push(empty_row);
            } else {
                let mut pos = 0;
                let mut is_first_chunk = true;
                while pos < logical_cells.len() {
                    let mut chunk = Vec::with_capacity(target_cols);
                    let mut col = 0;
                    let chunk_start = pos;

                    while pos < logical_cells.len() && col < target_cols {
                        let mut cell = logical_cells[pos];
                        if cell.is_wide_spacer() {
                            // Never emit an orphan WIDE_SPACER; paired spacers are pushed
                            // atomically with their WIDE lead cell below.
                            pos += 1;
                            continue;
                        }
                        if cell.is_wide() {
                            if target_cols == 1 {
                                // A 1-column viewport cannot hold a 2-column glyph; degrade
                                // the lead cell to single-width and skip its trailing spacer.
                                cell.flags.remove(CellFlags::WIDE);
                                chunk.push(cell);
                                col += 1;
                                pos += 1;
                                if logical_cells.get(pos).is_some_and(|c| c.is_wide_spacer()) {
                                    pos += 1;
                                }
                                continue;
                            }
                            if col + 1 == target_cols {
                                // Wide char cannot split across line boundary; wrap to next row.
                                break;
                            }
                            chunk.push(cell);
                            col += 1;
                            pos += 1;
                            if let Some(&spacer) = logical_cells.get(pos)
                                && spacer.is_wide_spacer()
                            {
                                chunk.push(spacer);
                                col += 1;
                                pos += 1;
                            } else {
                                // Synthesize matching spacer if the source row was truncated.
                                chunk.push(Cell::new(
                                    0,
                                    cell.style_id,
                                    CellFlags::WIDE_SPACER,
                                    cell.hyperlink_id,
                                ));
                                col += 1;
                            }
                            continue;
                        }
                        chunk.push(cell);
                        col += 1;
                        pos += 1;
                    }
                    chunk.resize(target_cols, Cell::EMPTY);

                    let wrapped = pos < logical_cells.len();
                    if let Some(cur_off) = cursor_logical_offset
                        && cur_off >= chunk_start
                        && (cur_off < pos || !wrapped)
                    {
                        new_abs_cursor_row = reflowed.len();
                        new_abs_cursor_col = (cur_off - chunk_start).min(target_cols - 1);
                    }
                    let mut new_row = GridRow::from_cells(
                        chunk,
                        wrapped,
                        if is_first_chunk {
                            logical_mark.take()
                        } else {
                            None
                        },
                    );
                    if is_first_chunk {
                        new_row.command_exit_code = logical_exit_code.take();
                        new_row.command_executed = logical_executed;
                        logical_executed = false;
                    }
                    reflowed.push(new_row);
                    is_first_chunk = false;
                }
            }
            idx = line_end + 1;
        }

        while reflowed.len() < target_rows {
            reflowed.push(GridRow::new(target_cols, Cell::EMPTY));
        }

        self.scrollback.clear();
        let viewport_start = reflowed.len().saturating_sub(target_rows);
        let mut iter = reflowed.into_iter();
        for row in iter.by_ref().take(viewport_start) {
            self.scrollback.push(row);
        }
        self.lines = iter.collect();
        self.cols = target_cols;
        self.rows = target_rows;
        self.cursor.row = new_abs_cursor_row
            .saturating_sub(viewport_start)
            .min(target_rows - 1);
        self.cursor.col = new_abs_cursor_col.min(target_cols - 1);
        self.cursor.pending_wrap = false;
        self.reset_margins();
        self.full_dirty = true;
    }
}
