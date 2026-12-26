//! Per-pane soft-wrap visual-row cache and monospace wrap estimator.
//!
//! Vertical scrolling operates in *visual-row* pixels (`1 visual row == line_height`),
//! so a line that soft-wraps to `k` rows contributes `k - 1` extra visual rows to
//! the document's height and scrolls smoothly through every wrapped row without
//! teleporting when its first row crosses the top of the viewport.
//!
//! Computing `shape_text` for every line in a large file (e.g. 146k-line
//! `THIRD-PARTY-LICENSES.md`) would be too slow, so we populate each line's
//! extra-row count with a fast pure-Rust monospace word-wrap estimate (with an
//! O(1) byte-length fast path for short lines) and refine every visible line to
//! the platform text shaper's exact `WrappedLine::row_count()` after layout.

use std::ops::Range;

use gpui::{Context, px};
use unicode_width::UnicodeWidthChar;

use super::{Document, Editor};
use crate::buffer::Buffer;

/// Chunk size for block prefix sums of extra wrap rows. 256 lines per chunk
/// keeps per-frame prefix/lookup queries fast even on 100k+ line files while
/// keeping single-line measurement updates O(1).
const CHUNK_SIZE: usize = 256;

/// High bit marks an entry whose row count was measured directly by GPUI's
/// `shape_text` rather than estimated in Rust.
const MEASURED_BIT: u16 = 0x8000;
const EXTRA_MASK: u16 = 0x7FFF;

/// Parameters that determine a pane's soft-wrap geometry. When any field
/// changes (buffer edit, window resize, font zoom, tab width, overlay change,
/// or active/selected status), the pane's [`WrapCache`] is rebuilt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WrapKey {
    pub(crate) doc_id: u64,
    pub(crate) buffer_tick: u64,
    pub(crate) wrap_width_bits: u32,
    pub(crate) em_bits: u32,
    pub(crate) font_size_bits: u32,
    pub(crate) tab_width: usize,
    pub(crate) selected: bool,
    pub(crate) overlay_rev: u64,
    pub(crate) narrow_start: usize,
    pub(crate) narrow_end: usize,
}

/// Cached per-line extra visual rows (`wrapped_rows - 1`) for one pane.
#[derive(Clone, Debug, Default)]
pub(crate) struct WrapCache {
    active: bool,
    key: WrapKey,
    /// Available text-area width in px (used for incremental single-line
    /// re-estimation when cursor-line reveal or ghost text changes).
    wrap_width: f32,
    /// Monospace character advance `em` in px.
    em: f32,
    /// Buffer line currently revealed (holes suppressed) because point sits on
    /// it, if the buffer has `overlay-hide` ranges.
    revealed_line: Option<usize>,
    /// `(line, first_line_byte_len)` of the currently spliced ghost suggestion,
    /// if any.
    ghost_line: Option<(usize, usize)>,
    /// One entry per buffer line: `(entry & EXTRA_MASK)` is extra visual rows
    /// beyond 1; `(entry & MEASURED_BIT) != 0` means measured by `shape_text`.
    extra: Vec<u16>,
    /// Sum of extra wrap rows for each [`CHUNK_SIZE`]-line chunk.
    chunks: Vec<u32>,
    /// Sum of extra wrap rows across all buffer lines.
    total_extra: usize,
}

impl WrapCache {
    /// Whether this cache currently holds active word-wrap geometry.
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    /// Disable and clear cached wrap counts (when word-wrap is off or pane
    /// geometry is not yet known).
    pub(crate) fn clear(&mut self) {
        if self.active {
            self.active = false;
            self.key = WrapKey::default();
            self.wrap_width = 0.0;
            self.em = 0.0;
            self.revealed_line = None;
            self.ghost_line = None;
            self.extra.clear();
            self.chunks.clear();
            self.total_extra = 0;
        }
    }

    /// Stored wrap-width / `em` / `tab_width` parameters, when active.
    pub(crate) fn metrics(&self) -> Option<(f32, f32, usize)> {
        self.active
            .then_some((self.wrap_width, self.em, self.key.tab_width))
    }

    /// Extra visual rows (`wrapped_rows - 1`) for buffer `line` (0 if inactive
    /// or out of bounds).
    pub(crate) fn extra_at(&self, line: usize) -> usize {
        if !self.active {
            return 0;
        }
        self.extra
            .get(line)
            .map_or(0, |&v| (v & EXTRA_MASK) as usize)
    }

    /// Total extra visual rows across all lines in the buffer.
    pub(crate) fn total_extra(&self) -> usize {
        if !self.active {
            return 0;
        }
        self.total_extra
    }

    /// Sum of extra visual rows for lines strictly before `line`.
    pub(crate) fn extra_before(&self, line: usize) -> usize {
        if !self.active || self.total_extra == 0 || line == 0 {
            return 0;
        }
        let end = line.min(self.extra.len());
        let full_chunks = end / CHUNK_SIZE;
        let mut sum: usize = self.chunks[..full_chunks].iter().map(|&c| c as usize).sum();
        for &v in &self.extra[full_chunks * CHUNK_SIZE..end] {
            sum += (v & EXTRA_MASK) as usize;
        }
        sum
    }

    /// Sum of extra visual rows for lines in `range`.
    pub(crate) fn extra_in_range(&self, range: Range<usize>) -> usize {
        if !self.active || self.total_extra == 0 || range.start >= range.end {
            return 0;
        }
        let start = range.start.min(self.extra.len());
        let end = range.end.min(self.extra.len());
        if start >= end {
            return 0;
        }
        self.extra_before(end) - self.extra_before(start)
    }

    /// Find the buffer line covering `target_row` (in 0-based visual rows) and
    /// its starting visual row, assuming every buffer line is visible and has
    /// no folds/images/scales/ghost-tail/narrowing.
    pub(crate) fn line_at_visual_row(&self, target_row: usize) -> (usize, usize) {
        let n = self.extra.len();
        if n == 0 {
            return (0, 0);
        }
        let mut line_base = 0usize;
        let mut row_base = 0usize;
        for (ci, &chunk_extra) in self.chunks.iter().enumerate() {
            let chunk_lines = (n - line_base).min(CHUNK_SIZE);
            let chunk_rows = chunk_lines + chunk_extra as usize;
            if row_base + chunk_rows > target_row {
                let start = ci * CHUNK_SIZE;
                let end = start + chunk_lines;
                for (offset, &entry) in self.extra[start..end].iter().enumerate() {
                    let i = start + offset;
                    let line_rows = 1 + (entry & EXTRA_MASK) as usize;
                    if row_base + line_rows > target_row {
                        return (i, row_base);
                    }
                    row_base += line_rows;
                }
                return (end.saturating_sub(1), row_base);
            }
            line_base += chunk_lines;
            row_base += chunk_rows;
        }
        (n - 1, row_base.saturating_sub(1 + self.extra_at(n - 1)))
    }

    /// Ensure the cache matches `key` and the current `revealed_line` /
    /// `ghost_line`. Rebuilds the full table only when `key` changes; when only
    /// `revealed_line` or `ghost_line` changed, re-estimates only those 1–2
    /// affected lines.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync<F>(
        &mut self,
        key: WrapKey,
        wrap_width: f32,
        em: f32,
        line_count: usize,
        revealed_line: Option<usize>,
        ghost_line: Option<(usize, usize)>,
        mut estimate_line: F,
    ) where
        F: FnMut(usize) -> u16,
    {
        if self.active && self.key == key && self.extra.len() == line_count {
            // Only re-estimate lines whose reveal/ghost state changed.
            if self.revealed_line != revealed_line {
                let old = self.revealed_line;
                self.revealed_line = revealed_line;
                if let Some(l) = old
                    && l < line_count
                {
                    let est = estimate_line(l);
                    self.set_entry(l, est & EXTRA_MASK);
                }
                if let Some(l) = revealed_line
                    && l < line_count
                    && Some(l) != old
                {
                    let est = estimate_line(l);
                    self.set_entry(l, est & EXTRA_MASK);
                }
            }
            if self.ghost_line != ghost_line {
                let old = self.ghost_line.map(|(l, _)| l);
                let new = ghost_line.map(|(l, _)| l);
                self.ghost_line = ghost_line;
                if let Some(l) = old
                    && l < line_count
                {
                    let est = estimate_line(l);
                    self.set_entry(l, est & EXTRA_MASK);
                }
                if let Some(l) = new
                    && l < line_count
                    && Some(l) != old
                {
                    let est = estimate_line(l);
                    self.set_entry(l, est & EXTRA_MASK);
                }
            }
            return;
        }

        self.active = true;
        self.key = key;
        self.wrap_width = wrap_width;
        self.em = em;
        self.revealed_line = revealed_line;
        self.ghost_line = ghost_line;
        self.extra.clear();
        self.extra.reserve(line_count);
        self.chunks.clear();
        self.chunks.reserve(line_count.div_ceil(CHUNK_SIZE));
        self.total_extra = 0;

        let mut chunk_sum = 0u32;
        for i in 0..line_count {
            let e = estimate_line(i).min(EXTRA_MASK);
            self.extra.push(e);
            chunk_sum += e as u32;
            self.total_extra += e as usize;
            if (i + 1) % CHUNK_SIZE == 0 {
                self.chunks.push(chunk_sum);
                chunk_sum = 0;
            }
        }
        if !line_count.is_multiple_of(CHUNK_SIZE) {
            self.chunks.push(chunk_sum);
        }
    }

    /// Record an exact measurement from `shape_text` for `line`. Returns the
    /// signed row delta (`new_extra - old_extra`), or `0` if unchanged.
    pub(crate) fn set_measured(&mut self, line: usize, actual_extra: u16) -> isize {
        if !self.active || line >= self.extra.len() {
            return 0;
        }
        let clamped = actual_extra.min(EXTRA_MASK);
        let old = (self.extra[line] & EXTRA_MASK) as isize;
        let new = clamped as isize;
        self.set_entry(line, clamped | MEASURED_BIT);
        new - old
    }

    fn set_entry(&mut self, line: usize, encoded: u16) {
        let old = (self.extra[line] & EXTRA_MASK) as usize;
        let new = (encoded & EXTRA_MASK) as usize;
        self.extra[line] = encoded;
        if new != old {
            let ci = line / CHUNK_SIZE;
            if new > old {
                let d = new - old;
                self.chunks[ci] += d as u32;
                self.total_extra += d;
            } else {
                let d = old - new;
                self.chunks[ci] -= d as u32;
                self.total_extra -= d;
            }
        }
    }
}

/// Number of monospace columns that fit in `avail_px` given character advance
/// `em`. Always at least 1.
pub(crate) fn wrap_cols(avail_px: f32, em: f32) -> usize {
    if em <= 0.0 || !avail_px.is_finite() {
        return usize::MAX;
    }
    (avail_px / em).floor().max(1.0) as usize
}

/// Estimate extra visual rows (`wrapped_rows - 1`) for buffer `line` directly
/// from `buffer.rope()`, using a zero-allocation byte-length fast path for
/// short lines.
pub(crate) fn estimate_rope_line_extra(
    buffer: &Buffer,
    line: usize,
    max_cols: usize,
    tab_width: usize,
    holes: &[(usize, usize)],
    ghost_first_len: usize,
) -> u16 {
    if max_cols == usize::MAX {
        return 0;
    }
    let slice = buffer.rope().line(line);
    let mut byte_len = slice.len_bytes();
    if byte_len > 0 && slice.byte(byte_len - 1) == b'\n' {
        byte_len -= 1;
        if byte_len > 0 && slice.byte(byte_len - 1) == b'\r' {
            byte_len -= 1;
        }
    }
    // Fast path: for every non-tab UTF-8 character, display width <= UTF-8
    // byte length. If byte_len + ghost_first_len <= max_cols and there is no
    // tab, the line is guaranteed to fit in 1 visual row without allocating.
    if holes.is_empty() && byte_len + ghost_first_len <= max_cols {
        let mut has_tab = false;
        let mut rem = byte_len;
        for chunk in slice.chunks() {
            let take = chunk.len().min(rem);
            if memchr::memchr(b'\t', &chunk.as_bytes()[..take]).is_some() {
                has_tab = true;
                break;
            }
            rem -= take;
            if rem == 0 {
                break;
            }
        }
        if !has_tab {
            return 0;
        }
    }

    let (_, mut text) = buffer.line(line);
    if !holes.is_empty() {
        text = strip_holes(&text, holes);
    }
    if ghost_first_len > 0 {
        // Ghost text width adds characters at point; approximate with ASCII
        // spaces/chars of the same byte length when not passed verbatim.
        let (rows, _) = wrap_text_metrics(&text, max_cols, tab_width, None, ghost_first_len);
        return rows.saturating_sub(1).min(EXTRA_MASK as usize) as u16;
    }
    let (rows, _) = wrap_text_metrics(&text, max_cols, tab_width, None, 0);
    rows.saturating_sub(1).min(EXTRA_MASK as usize) as u16
}

/// Estimate which 0-based visual sub-row within `text` contains `cursor_rel`
/// (a line-relative byte offset into the display text).
pub(crate) fn estimate_cursor_sub_row(
    text: &str,
    cursor_rel: usize,
    max_cols: usize,
    tab_width: usize,
) -> usize {
    if max_cols == usize::MAX || text.is_empty() || cursor_rel == 0 {
        return 0;
    }
    let (_, sub_row) = wrap_text_metrics(text, max_cols, tab_width, Some(cursor_rel), 0);
    sub_row
}

fn strip_holes(text: &str, holes: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for &(hs, he) in holes {
        let hs = hs.min(text.len());
        let he = he.min(text.len());
        if hs > pos && text.is_char_boundary(pos) && text.is_char_boundary(hs) {
            out.push_str(&text[pos..hs]);
        }
        pos = he.max(pos);
    }
    if pos < text.len() && text.is_char_boundary(pos) {
        out.push_str(&text[pos..]);
    }
    out
}

/// Monospace word-wrap simulation: returns `(total_visual_rows, cursor_sub_row)`.
///
/// Breaks on whitespace (`' '`, `'\t'`) and after soft word-break punctuation
/// (`'-'`, `'/'`) to closely match CoreText / CosmicText / DirectWrite line
/// breaking. Tokens wider than `max_cols` hard-break across rows. Any residual
/// ±1-row difference against the platform shaper is corrected to exact values
/// by `WrapCache::set_measured` as soon as the line is painted.
pub(crate) fn wrap_text_metrics(
    text: &str,
    max_cols: usize,
    tab_width: usize,
    cursor_byte: Option<usize>,
    extra_tail_cols: usize,
) -> (usize, usize) {
    let max_cols = max_cols.max(1);
    let tab_width = tab_width.max(1);

    if cursor_byte.is_none()
        && extra_tail_cols == 0
        && text.len() <= max_cols
        && !text.as_bytes().contains(&b'\t')
    {
        return (1, 0);
    }

    let mut row = 0usize;
    let mut col = 0usize;
    let mut cursor_row = 0usize;
    let mut cursor_found = false;

    let bytes = text.as_bytes();
    let len = text.len();
    let mut idx = 0usize;

    while idx < len {
        let ch = text[idx..].chars().next().unwrap();
        let ch_len = ch.len_utf8();

        if ch == ' ' || ch == '\t' {
            if let Some(cb) = cursor_byte
                && !cursor_found
                && cb <= idx
            {
                cursor_row = row;
                cursor_found = true;
            }
            let w = if ch == '\t' {
                tab_width - (col % tab_width)
            } else {
                1
            };
            col += w;
            idx += ch_len;
            continue;
        }

        // Scan one unbreakable token: runs of non-whitespace, ending after
        // soft break-after chars (`'-'`, `'/'`) so hyphenated words and URLs
        // wrap similarly to platform text shapers.
        let tok_start = idx;
        let mut tok_w = 0usize;
        while idx < len {
            let c = text[idx..].chars().next().unwrap();
            if c == ' ' || c == '\t' {
                break;
            }
            let w = if c.is_ascii() {
                1
            } else {
                UnicodeWidthChar::width(c).unwrap_or(0)
            };
            tok_w += w;
            idx += c.len_utf8();
            if (c == '-' || c == '/') && idx < len && bytes[idx] != b' ' && bytes[idx] != b'\t' {
                break;
            }
        }
        let tok_end = idx;

        if col > 0 && col + tok_w > max_cols {
            row += 1;
            col = 0;
        }

        if col + tok_w <= max_cols {
            if let Some(cb) = cursor_byte
                && !cursor_found
                && cb < tok_end
            {
                cursor_row = row;
                cursor_found = true;
            }
            col += tok_w;
        } else {
            // Token itself is wider than max_cols: hard-break character by character.
            let mut p = tok_start;
            while p < tok_end {
                let c = text[p..].chars().next().unwrap();
                let w = if c.is_ascii() {
                    1
                } else {
                    UnicodeWidthChar::width(c).unwrap_or(0)
                };
                if col > 0 && col + w > max_cols {
                    row += 1;
                    col = 0;
                }
                if let Some(cb) = cursor_byte
                    && !cursor_found
                    && cb <= p
                {
                    cursor_row = row;
                    cursor_found = true;
                }
                col += w;
                p += c.len_utf8();
            }
        }
    }

    if extra_tail_cols > 0 {
        let total = col + extra_tail_cols;
        if total > max_cols {
            row += (total - 1) / max_cols;
        }
    }

    if let Some(cb) = cursor_byte
        && !cursor_found
        && cb >= len
    {
        cursor_row = row;
    }

    (row + 1, cursor_row)
}

impl Editor {
    /// Ensure pane `pane_id`'s soft-wrap cache matches its current buffer,
    /// width, font metrics, and overlay state. Called at the start of
    /// `EditorElement::prepaint` before row layout runs.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_pane_wrap(
        &mut self,
        pane_id: usize,
        word_wrap: bool,
        text_area_w: f32,
        em: f32,
        font_size: f32,
        tab_width: usize,
    ) {
        let Some(pane_idx) = self.panes.iter().position(|p| p.id == pane_id) else {
            return;
        };
        if !word_wrap || text_area_w <= 0.0 || em <= 0.0 {
            self.panes[pane_idx].wrap.clear();
            return;
        }
        let selected = pane_id == self.selected_pane;
        let pane_buf_name = self.panes[pane_idx].buffer.clone();
        let doc: &Document = if selected {
            &self.active
        } else {
            self.inactive
                .iter()
                .find(|d| d.name == pane_buf_name)
                .unwrap_or(&self.active)
        };
        let line_count = doc.buffer.line_count();
        let (narrow_start, narrow_end) = doc
            .narrow
            .as_ref()
            .map_or((0, usize::MAX), |r| (r.start, r.end));
        let key = WrapKey {
            doc_id: doc.id,
            buffer_tick: doc.buffer.tick(),
            wrap_width_bits: text_area_w.to_bits(),
            em_bits: em.to_bits(),
            font_size_bits: font_size.to_bits(),
            tab_width,
            selected,
            overlay_rev: if selected { doc.overlays.wrap_rev } else { 0 },
            narrow_start,
            narrow_end,
        };
        let cursor_byte = if selected {
            if doc.selection_reversed {
                doc.selected_range.start
            } else {
                doc.selected_range.end
            }
        } else {
            0
        };
        let revealed_line = (selected && !doc.overlays.hidden.is_empty())
            .then(|| doc.buffer.line_index_at_byte(cursor_byte));
        let ghost_info = if selected && doc.selected_range.is_empty() {
            doc.ghost.as_ref().filter(|g| g.at == cursor_byte).map(|g| {
                let gl = doc.buffer.line_index_at_byte(g.at);
                let first_len = g.text.split('\n').next().unwrap_or("").len();
                (gl, first_len)
            })
        } else {
            None
        };
        let has_hidden = selected && !doc.overlays.hidden.is_empty();
        let has_indents = selected && !doc.overlays.indents.is_empty();
        let has_scales = selected && !doc.overlays.scales.is_empty();

        self.panes[pane_idx].wrap.sync(
            key,
            text_area_w,
            em,
            line_count,
            revealed_line,
            ghost_info,
            |i| {
                if has_scales && doc.overlays.scale(i) > 1.0 {
                    return 0;
                }
                let mut reveal_cols = 0usize;
                let holes = if has_hidden {
                    let h = doc.overlays.holes_in_line(doc.buffer.line_range(i));
                    if Some(i) == revealed_line {
                        reveal_cols = h.iter().map(|&(s, e)| e - s).sum();
                        Vec::new()
                    } else {
                        h
                    }
                } else {
                    Vec::new()
                };
                let indent_cols = if has_indents {
                    doc.overlays.indent(i).saturating_sub(reveal_cols)
                } else {
                    0
                };
                let avail_px = (text_area_w - indent_cols as f32 * em).max(1.0);
                let max_cols = wrap_cols(avail_px, em);
                let ghost_first_len = match ghost_info {
                    Some((gl, len)) if gl == i => len,
                    _ => 0,
                };
                estimate_rope_line_extra(
                    &doc.buffer,
                    i,
                    max_cols,
                    tab_width,
                    &holes,
                    ghost_first_len,
                )
            },
        );
    }

    /// Cached extra visual rows (`wrapped_rows - 1`) for buffer `line` in `pane_id`.
    pub fn pane_wrap_extra(&self, pane_id: usize, line: usize) -> usize {
        self.panes
            .iter()
            .find(|p| p.id == pane_id)
            .map_or(0, |p| p.wrap.extra_at(line))
    }

    /// Cached extra visual rows for buffer `line` in the selected pane.
    pub(super) fn wrap_extra_at(&self, line: usize) -> usize {
        self.pane_wrap_extra(self.selected_pane, line)
    }

    /// Extra visual rows from soft-wrapping for all visible (non-folded,
    /// in-narrow) lines before `line` (or the whole visible buffer when `None`).
    fn wrap_extra_visible_before(&self, line: Option<usize>) -> usize {
        let Some(pane) = self.panes.iter().find(|p| p.id == self.selected_pane) else {
            return 0;
        };
        if !pane.wrap.is_active() || pane.wrap.total_extra() == 0 {
            return 0;
        }
        let count = self.active.buffer.line_count();
        if self.active.overlays.folds.is_empty() && self.active.narrow.is_none() {
            return match line {
                Some(l) => pane.wrap.extra_before(l),
                None => pane.wrap.total_extra(),
            };
        }
        let (first, last) = self.narrow_lines().unwrap_or((0, count.saturating_sub(1)));
        let end = line.unwrap_or(count).min(last + 1).max(first);
        if first >= end {
            return 0;
        }
        let mut total = pane.wrap.extra_in_range(first..end);
        let folds = &self.active.overlays.folds;
        if folds.is_empty() {
            return total;
        }
        if folds.len() == 1 {
            let f = &folds[0];
            let s = f.start.max(first);
            let e = f.end.min(end);
            if s < e {
                total = total.saturating_sub(pane.wrap.extra_in_range(s..e));
            }
            return total;
        }
        let mut clipped: Vec<(usize, usize)> = folds
            .iter()
            .filter_map(|f| {
                let s = f.start.max(first);
                let e = f.end.min(end);
                (s < e).then_some((s, e))
            })
            .collect();
        clipped.sort_unstable();
        let mut merged_s = 0usize;
        let mut merged_e = 0usize;
        for (s, e) in clipped {
            if merged_e == 0 {
                merged_s = s;
                merged_e = e;
            } else if s <= merged_e {
                merged_e = merged_e.max(e);
            } else {
                total = total.saturating_sub(pane.wrap.extra_in_range(merged_s..merged_e));
                merged_s = s;
                merged_e = e;
            }
        }
        if merged_e > merged_s {
            total = total.saturating_sub(pane.wrap.extra_in_range(merged_s..merged_e));
        }
        total
    }

    pub(super) fn wrap_extra_total(&self) -> usize {
        self.wrap_extra_visible_before(None)
    }

    pub(super) fn wrap_extra_before(&self, line: usize) -> usize {
        self.wrap_extra_visible_before(Some(line))
    }

    /// Total visual rows in `pane_id` (for scroll clamping and scrollbar sizing).
    pub fn pane_display_row_count(&self, pane_id: usize) -> usize {
        if pane_id == self.selected_pane {
            return self.display_line_count();
        }
        let buf = self.pane_buffer(pane_id);
        let total_lines = buf.line_count();
        if total_lines == 0 {
            return 0;
        }
        let (lo, hi) = self
            .pane_narrow(pane_id)
            .map(|r| {
                (
                    buf.line_index_at_byte(r.start),
                    buf.line_index_at_byte(r.end),
                )
            })
            .unwrap_or((0, total_lines - 1));
        let hi = hi.min(total_lines - 1);
        let base = hi.saturating_sub(lo) + 1;
        let wrap = self
            .panes
            .iter()
            .find(|p| p.id == pane_id)
            .map_or(0, |p| p.wrap.extra_in_range(lo..(hi + 1)));
        base + wrap
    }

    /// Starting visual row of buffer `line` in `pane_id`.
    fn pane_visual_row_of_line(&self, pane_id: usize, line: usize) -> usize {
        if pane_id == self.selected_pane {
            return self.display_row_of_line(line);
        }
        let buf = self.pane_buffer(pane_id);
        let lo = self
            .pane_narrow(pane_id)
            .map_or(0, |r| buf.line_index_at_byte(r.start));
        let end = line.max(lo);
        let base = end - lo;
        let wrap = self
            .panes
            .iter()
            .find(|p| p.id == pane_id)
            .map_or(0, |p| p.wrap.extra_in_range(lo..end));
        base + wrap
    }

    /// Collect `(first_top_row, rows)` for `pane_id` covering visual rows
    /// `[first_row, last_row)`. Uses the wrap cache's chunk prefix sums when
    /// no folds/images/scales/ghost/narrowing are active, so jumping into a
    /// large wrapped buffer is fast.
    #[allow(clippy::too_many_arguments)]
    pub fn pane_visible_lines(
        &self,
        pane_id: usize,
        first_row: usize,
        last_row: usize,
        folds: bool,
        images: bool,
        scales: bool,
        ghost_rows: Option<(usize, usize)>,
        narrow_lines: Option<(usize, usize)>,
    ) -> (usize, Vec<usize>) {
        let total_lines = self.pane_buffer(pane_id).line_count();
        if total_lines == 0 || first_row >= last_row {
            return (first_row, Vec::new());
        }
        let dynamic = folds || images || scales || ghost_rows.is_some() || narrow_lines.is_some();
        let pane_wrap = self.panes.iter().find(|p| p.id == pane_id).map(|p| &p.wrap);

        if !dynamic {
            match pane_wrap {
                Some(w) if w.is_active() => {
                    let (start_line, mut r) = w.line_at_visual_row(first_row);
                    let first_top_row = r;
                    let mut v = Vec::new();
                    for i in start_line..total_lines {
                        let line_rows = 1 + w.extra_at(i);
                        if r < last_row && r + line_rows > first_row {
                            v.push(i);
                        }
                        r += line_rows;
                        if r >= last_row {
                            break;
                        }
                    }
                    return (first_top_row, v);
                }
                _ => {
                    let end = last_row.min(total_lines);
                    return (first_row, (first_row..end).collect());
                }
            }
        }

        let mut v = Vec::new();
        let mut r = 0usize;
        let mut first_top_row = first_row;
        let (lo, hi) = narrow_lines.unwrap_or((0, total_lines.saturating_sub(1)));
        for i in lo..(hi + 1).min(total_lines) {
            if folds && self.is_line_invisible(i) {
                continue;
            }
            let text_extra = if scales && self.line_scale(i) > 1.0 {
                self.scale_rows_at(i)
            } else {
                pane_wrap.map_or(0, |w| w.extra_at(i))
            };
            let line_rows = 1
                + text_extra
                + if images { self.image_rows_at(i) } else { 0 }
                + match ghost_rows {
                    Some((g, rows)) if g == i => rows,
                    _ => 0,
                };
            if r < last_row && r + line_rows > first_row {
                if v.is_empty() {
                    first_top_row = r;
                }
                v.push(i);
            }
            r += line_rows;
            if r >= last_row {
                break;
            }
        }
        (first_top_row, v)
    }

    /// Record exact shaped wrap counts from `EditorElement::prepaint` into
    /// `pane_id`'s cache. If a line partially scrolled off the top of the
    /// viewport changed height, shifts the pane's scroll offset by the delta so
    /// lines below stay visually anchored; clamps scroll to the updated maximum
    /// and notifies if geometry changed.
    pub fn record_pane_wrap_measurements(
        &mut self,
        pane_id: usize,
        measured: &[(usize, u16)],
        lh: f32,
        viewport_h: f32,
        cx: &mut Context<Self>,
    ) {
        if lh <= 0.0 || viewport_h <= 0.0 {
            return;
        }
        let Some(pane_idx) = self.panes.iter().position(|p| p.id == pane_id) else {
            return;
        };
        let selected = pane_id == self.selected_pane;
        let pinned_bottom = if selected {
            std::mem::take(&mut self.scroll_pinned_bottom)
        } else {
            false
        };
        let old_max = (self.pane_display_row_count(pane_id) as f32 * lh - viewport_h).max(0.0);
        let old_scroll = f32::from(self.pane_scroll(pane_id));
        let mut new_scroll = old_scroll;
        let mut any_changed = false;

        for &(line, actual_extra) in measured {
            if self.panes[pane_idx].wrap.extra_at(line) != actual_extra as usize {
                let line_top_row = self.pane_visual_row_of_line(pane_id, line);
                let delta = self.panes[pane_idx].wrap.set_measured(line, actual_extra);
                if delta != 0 {
                    any_changed = true;
                    // Anchor lines below when a partially-scrolled-off top line
                    // changes height.
                    if (line_top_row as f32) * lh < new_scroll {
                        new_scroll = (new_scroll + delta as f32 * lh).max(0.0);
                    }
                }
            }
        }

        let new_max = (self.pane_display_row_count(pane_id) as f32 * lh - viewport_h).max(0.0);
        if pinned_bottom && new_max > old_max {
            new_scroll = new_max;
        }
        new_scroll = new_scroll.clamp(0.0, new_max);
        if (new_scroll - old_scroll).abs() > 0.5 {
            if selected {
                self.active.scroll_offset = px(new_scroll);
            } else {
                self.panes[pane_idx].scroll = px(new_scroll);
            }
            any_changed = true;
        }
        if any_changed {
            cx.notify();
        }
    }

    /// Estimate the 0-based visual sub-row of `byte_offset` within buffer
    /// `line` in the selected pane (0 when unwrapped or on a scaled heading).
    pub(super) fn cursor_wrap_sub_row(&self, line: usize, byte_offset: usize) -> usize {
        if !self.word_wrap || self.line_scale(line) > 1.0 {
            return 0;
        }
        let max_extra = self.wrap_extra_at(line);
        if max_extra == 0 {
            return 0;
        }
        let Some((wrap_width, em, tab_width)) = self
            .panes
            .iter()
            .find(|p| p.id == self.selected_pane)
            .and_then(|p| p.wrap.metrics())
        else {
            return 0;
        };
        let reveal_cols: usize = if !self.active.overlays.hidden.is_empty() {
            self.active
                .overlays
                .holes_in_line(self.active.buffer.line_range(line))
                .iter()
                .map(|&(s, e)| e - s)
                .sum()
        } else {
            0
        };
        let indent_cols = self.line_indent(line).saturating_sub(reveal_cols);
        let avail_px = (wrap_width - indent_cols as f32 * em).max(1.0);
        let max_cols = wrap_cols(avail_px, em);
        let (range, text) = self.active.buffer.line(line);
        let rel = byte_offset.saturating_sub(range.start).min(text.len());
        estimate_cursor_sub_row(&text, rel, max_cols, tab_width).min(max_extra)
    }

    /// Map a 0-based visual row in the selected pane back to the buffer line
    /// occupying it (clamped to the last buffer line).
    pub(super) fn buffer_line_at_visual_row(&self, target_row: usize) -> usize {
        let count = self.active.buffer.line_count();
        if count == 0 {
            return 0;
        }
        let folds = self.has_folds();
        let images = self.has_line_images();
        let scales = self.has_line_scales();
        let ghost_rows = self.ghost_rows();
        let narrow_lines = self.narrow_lines();
        let (_, rows) = self.pane_visible_lines(
            self.selected_pane,
            target_row,
            target_row + 1,
            folds,
            images,
            scales,
            ghost_rows,
            narrow_lines,
        );
        rows.first().copied().unwrap_or(count - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_text_short_and_word_boundaries() {
        assert_eq!(wrap_text_metrics("", 80, 4, None, 0), (1, 0));
        assert_eq!(wrap_text_metrics("hello world", 80, 4, None, 0), (1, 0));
        assert_eq!(wrap_text_metrics("hello world foo", 10, 4, None, 0), (2, 0));
        assert_eq!(
            wrap_text_metrics("0123456789abcdefghij", 10, 4, None, 0),
            (2, 0)
        );
        assert_eq!(wrap_text_metrics("foo-bar-baz", 10, 4, None, 0), (2, 0));
    }

    #[test]
    fn wrap_cursor_sub_row_tracks_wrapped_rows() {
        let text = "hello world foo";
        assert_eq!(estimate_cursor_sub_row(text, 0, 10, 4), 0);
        assert_eq!(estimate_cursor_sub_row(text, 5, 10, 4), 0);
        assert_eq!(estimate_cursor_sub_row(text, 6, 10, 4), 1);
        assert_eq!(estimate_cursor_sub_row(text, text.len(), 10, 4), 1);
    }

    #[test]
    fn cache_prefix_sums_and_measured_updates() {
        let mut cache = WrapCache::default();
        let key = WrapKey {
            doc_id: 1,
            buffer_tick: 1,
            wrap_width_bits: 400.0f32.to_bits(),
            em_bits: 10.0f32.to_bits(),
            font_size_bits: 14.0f32.to_bits(),
            tab_width: 4,
            selected: true,
            overlay_rev: 0,
            narrow_start: 0,
            narrow_end: usize::MAX,
        };
        // 600 lines across 3 chunks: every 10th line has 2 extra rows.
        cache.sync(key, 400.0, 10.0, 600, None, None, |i| {
            if i % 10 == 0 { 2 } else { 0 }
        });
        assert_eq!(cache.total_extra(), 120);
        assert_eq!(cache.extra_before(0), 0);
        assert_eq!(cache.extra_before(1), 2);
        assert_eq!(cache.extra_before(10), 2);
        assert_eq!(cache.extra_before(11), 4);
        assert_eq!(cache.extra_before(300), 60);

        // Lookup visual row -> (line, starting_visual_row).
        // Line 0 covers visual rows 0..3; line 1 covers 3..4.
        assert_eq!(cache.line_at_visual_row(0), (0, 0));
        assert_eq!(cache.line_at_visual_row(2), (0, 0));
        assert_eq!(cache.line_at_visual_row(3), (1, 3));

        // Measured update changes chunk sum and total in O(1).
        assert_eq!(cache.set_measured(0, 4), 2);
        assert_eq!(cache.total_extra(), 122);
        assert_eq!(cache.extra_before(1), 4);
        assert_eq!(cache.line_at_visual_row(4), (0, 0));
        assert_eq!(cache.line_at_visual_row(5), (1, 5));

        // Repeat with same value is a no-op.
        assert_eq!(cache.set_measured(0, 4), 0);
    }

    use gpui::{
        AppContext, Entity, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase,
        VisualContext, VisualTestContext, point, size,
    };

    use super::super::test_harness::{
        KeyStyle, TempFile, boot_startup, headless_settle, window_press, window_settle,
    };
    use super::super::{key_bindings, test_context};

    const README: &str = include_str!("../../README.md");

    fn paint_editor(ed: &Entity<Editor>, vcx: &mut VisualTestContext) {
        for _ in 0..3 {
            ed.update(vcx, |_, cx| cx.notify());
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();
        }
    }

    fn wheel_window(ed: &Entity<Editor>, vcx: &mut VisualTestContext, dy_px: f32) {
        let pos = ed.read_with(vcx, |e, _| {
            e.last_bounds
                .map(|b| point(b.left() + px(20.0), b.top() + px(20.0)))
                .unwrap_or_else(|| point(px(20.0), px(20.0)))
        });
        let ev = ScrollWheelEvent {
            position: pos,
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy_px))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        };
        ed.update_in(vcx, |e, window, cx| e.on_scroll_wheel(&ev, window, cx));
    }

    /// Apply a vertical wheel delta (negative = scroll down) directly to the
    /// headless editor using the same clamp + bottom-pin math as `on_scroll_wheel`.
    fn wheel_headless(e: &mut Editor, dy_px: f32) {
        let vh = f32::from(e.viewport_height);
        let max = e.max_scroll_offset(vh);
        let raw = f32::from(e.active.scroll_offset) - dy_px;
        e.scroll_pinned_bottom = dy_px < 0.0 && max > 0.0 && raw >= max;
        e.active.scroll_offset = px(raw.clamp(0.0, max));
    }

    /// Open `README.md` in a headless `Editor` (no window attached, so GPUI's
    /// headless `NoopTextSystem` — which never soft-wraps — doesn't overwrite
    /// wrapped row counts during tests) with markdown-mode headings/hides applied.
    fn open_readme_headless(cx: &mut TestAppContext) -> (Entity<Editor>, TempFile) {
        test_context(cx);
        let file = TempFile::new("wrap-readme", "README.md", README);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            boot_startup(e, KeyStyle::Emacs, cx);
            e.open_file(
                "README.md".to_string(),
                file.to_path_buf(),
                README.to_string(),
                cx,
            );
        });
        headless_settle(&ed, cx, 8);
        (ed, file)
    }

    fn open_readme_sized(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
    ) -> (Entity<Editor>, &mut VisualTestContext, TempFile) {
        test_context(cx);
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let file = TempFile::new("wrap-readme-win", "README.md", README);
        let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
        let handle = vcx.window_handle();
        vcx.simulate_window_resize(handle, size(px(w), px(h)));
        ed.update(vcx, |e, cx| {
            boot_startup(e, KeyStyle::Emacs, cx);
            e.open_file(
                "README.md".to_string(),
                file.to_path_buf(),
                README.to_string(),
                cx,
            );
        });
        let focus = ed.read_with(vcx, |e, _| e.focus_handle.clone());
        vcx.update(|window, cx| window.focus(&focus, cx));
        window_settle(&ed, vcx);
        paint_editor(&ed, vcx);
        (ed, vcx, file)
    }

    /// Seed realistic soft-wrap geometry directly on the selected pane.
    fn seed_wrap(e: &mut Editor, text_w: f32, em: f32, lh: f32, vh: f32) {
        e.viewport_width = px(text_w);
        e.viewport_height = px(vh);
        e.line_height = px(lh);
        e.char_width = px(em);
        e.word_wrap = true;
        let pane = e.selected_pane;
        e.sync_pane_wrap(pane, true, text_w, em, 14.0, 4);
    }

    /// Simulate `EditorElement::prepaint`'s visual-row line layout for the
    /// selected pane at its current `scroll_offset`: returns `(line_idx, top, height)`
    /// for each visible line covering `[0, viewport_h]`.
    fn simulate_layout(e: &Editor) -> Vec<(usize, f32, f32)> {
        let pane = e.selected_pane;
        let lh = f32::from(e.line_height);
        let vh = f32::from(e.viewport_height);
        let display_count = e.pane_display_row_count(pane);
        let max_scroll = (display_count as f32 * lh - vh).max(0.0);
        let scroll = f32::from(e.active.scroll_offset).clamp(0.0, max_scroll);
        let first_row = (scroll / lh).floor().max(0.0) as usize;
        let visible = (vh / lh).ceil() as usize + 1;
        let last_row = (first_row + visible + 8).min(display_count);
        let folds = e.has_folds();
        let images = e.has_line_images();
        let scales = e.has_line_scales();
        let ghost_rows = e.ghost_rows();
        let narrow_lines = e.narrow_lines();
        let (first_top_row, rows) = e.pane_visible_lines(
            pane,
            first_row,
            last_row,
            folds,
            images,
            scales,
            ghost_rows,
            narrow_lines,
        );
        let mut y = first_top_row as f32 * lh - scroll;
        let mut out = Vec::new();
        for i in rows {
            if y >= vh {
                break;
            }
            let text_rows = if scales && e.line_scale(i) > 1.0 {
                1 + e.scale_rows_at(i)
            } else {
                1 + e.pane_wrap_extra(pane, i)
            };
            let h = text_rows as f32 * lh;
            out.push((i, y, h));
            y += h;
        }
        out
    }

    #[gpui::test]
    fn readme_wheel_scroll_reaches_last_line_flush_at_bottom(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 560.0, 8.0, 20.0, 360.0));

        let (logical_lines, scale_rows, visual_rows, max_scroll, vh) = ed.read_with(cx, |e, _| {
            (
                e.active.buffer.line_count(),
                e.scale_rows_total(),
                e.display_line_count(),
                e.max_scroll_offset(f32::from(e.viewport_height)),
                f32::from(e.viewport_height),
            )
        });
        assert!(
            visual_rows > logical_lines + scale_rows + 15,
            "README.md should wrap into many extra visual rows (visual={visual_rows}, logical={logical_lines}, scale={scale_rows})"
        );
        let unwrapped_max = ((logical_lines + scale_rows) as f32 * 20.0 - vh).max(0.0);
        assert!(
            max_scroll > unwrapped_max + 200.0,
            "wrapped max_scroll ({max_scroll}) must exceed unwrapped max ({unwrapped_max})"
        );

        // Wheel scroll all the way to the bottom.
        ed.update(cx, |e, _| {
            for _ in 0..80 {
                wheel_headless(e, -40.0);
            }
        });

        let (laid_out, scroll) = ed.read_with(cx, |e, _| {
            (simulate_layout(e), f32::from(e.active.scroll_offset))
        });
        let &(last_idx, last_top, last_h) = laid_out.last().expect("visible lines at bottom");
        let last_bottom = last_top + last_h;
        assert_eq!(
            last_idx,
            logical_lines - 1,
            "last line of README.md must be visible at bottom"
        );
        assert!(
            (last_bottom - vh).abs() <= 0.5,
            "last line bottom ({last_bottom}) should sit flush at viewport bottom ({vh}); scroll={scroll}, max={max_scroll}"
        );

        // Further downward scroll stays pinned cleanly at max_scroll.
        ed.update(cx, |e, _| wheel_headless(e, -200.0));
        let scroll_after = ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));
        assert!((scroll_after - max_scroll).abs() <= 0.5);
    }

    #[gpui::test]
    fn wrapped_scroll_moves_smoothly_without_teleport_jumps(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 480.0, 8.0, 20.0, 360.0));

        // Line 2 is README.md's long intro paragraph; verify it wraps to >= 4 rows.
        let (para_extra, lh) =
            ed.read_with(cx, |e, _| (e.wrap_extra_at(2), f32::from(e.line_height)));
        assert!(
            para_extra >= 3,
            "expected README intro paragraph to wrap to >= 4 visual rows, got extra={para_extra}"
        );

        let line_top = |e: &Editor, target: usize| {
            simulate_layout(e)
                .into_iter()
                .find(|&(i, _, _)| i == target)
                .map(|(_, top, _)| top)
        };

        // Track line 4 (below the wrapped intro paragraph) while scrolling past
        // EVERY visual row of line 2 in 5px steps. Previously, crossing the
        // first row of line 2 teleported line 4 upward by `para_extra * lh` px!
        ed.update(cx, |e, _| {
            let mut prev_top = line_top(e, 4).expect("line 4 visible initially");
            let step = 5.0f32;
            let steps = ((para_extra as f32 + 4.0) * lh / step).ceil() as usize;
            for s in 0..steps {
                wheel_headless(e, -step);
                let cur_top = line_top(e, 4).expect("line 4 still visible");
                let delta = prev_top - cur_top;
                assert!(
                    (delta - step).abs() <= 0.05,
                    "down step {s}: expected smooth {step}px shift, got {delta}px (prev={prev_top}, cur={cur_top})"
                );
                prev_top = cur_top;
                if cur_top < lh {
                    break;
                }
            }

            // Scroll smoothly back UP to 0 and verify zero jump in reverse too.
            for s in 0..steps {
                let before = f32::from(e.active.scroll_offset);
                if before <= 0.01 {
                    break;
                }
                let expected = step.min(before);
                wheel_headless(e, step);
                let cur_top = line_top(e, 4).expect("line 4 visible scrolling up");
                let delta = cur_top - prev_top;
                assert!(
                    (delta - expected).abs() <= 0.05,
                    "up step {s}: expected smooth {expected}px shift, got {delta}px (prev={prev_top}, cur={cur_top})"
                );
                prev_top = cur_top;
            }
        });
    }

    #[gpui::test]
    fn end_of_buffer_then_wheel_scroll_does_not_snap_back(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 560.0, 8.0, 20.0, 360.0));

        // Jump point to end-of-buffer and call ensure_cursor_visible.
        ed.update(cx, |e, cx| {
            let end = e.active.buffer.len();
            e.move_to(end, cx);
        });

        let (scroll_at_end, laid_out, vh) = ed.read_with(cx, |e, _| {
            (
                f32::from(e.active.scroll_offset),
                simulate_layout(e),
                f32::from(e.viewport_height),
            )
        });
        let &(_, last_top, last_h) = laid_out.last().expect("lines laid out at EOF");
        assert!(
            ((last_top + last_h) - vh).abs() <= 0.5,
            "end-of-buffer should place last line flush at bottom (bottom={}, vh={vh})",
            last_top + last_h
        );

        // Downward wheel tick at EOF must NOT snap back to unwrapped max_scroll.
        ed.update(cx, |e, _| wheel_headless(e, -20.0));
        let after_down = ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));
        assert!(
            (after_down - scroll_at_end).abs() <= 0.5,
            "wheel down snapped scroll from {scroll_at_end} to {after_down}"
        );

        // Small upward wheel tick moves up by exactly 20px.
        ed.update(cx, |e, _| wheel_headless(e, 20.0));
        let after_up = ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));
        assert!(
            ((after_down - after_up) - 20.0).abs() <= 0.5,
            "wheel up moved from {after_down} to {after_up} instead of 20px"
        );
    }

    #[gpui::test]
    fn short_wrapped_buffer_is_scrollable_to_bottom(cx: &mut TestAppContext) {
        test_context(cx);
        let long_para = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega ".repeat(4);
        let content = (0..10)
            .map(|i| format!("Paragraph {i}: {long_para}"))
            .collect::<Vec<_>>()
            .join("\n");
        let file = TempFile::new("wrap-short", "notes.txt", &content);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            boot_startup(e, KeyStyle::Emacs, cx);
            e.open_file("notes.txt".to_string(), file.to_path_buf(), content, cx);
            seed_wrap(e, 480.0, 8.0, 20.0, 360.0);
        });

        // 10 logical lines * 20px = 200px < 360px viewport, yet wrapping
        // overflows well past 360px and must scroll all the way to line 9.
        let max = ed.read_with(cx, |e, _| e.max_scroll_offset(f32::from(e.viewport_height)));
        assert!(
            max > 500.0,
            "wrapped 10-line buffer must overflow viewport, got max={max}"
        );

        ed.update(cx, |e, _| {
            for _ in 0..60 {
                wheel_headless(e, -60.0);
            }
        });

        let (laid_out, vh) = ed.read_with(cx, |e, _| {
            (simulate_layout(e), f32::from(e.viewport_height))
        });
        let &(last_idx, last_top, last_h) = laid_out.last().expect("lines laid out");
        assert_eq!(last_idx, 9, "must reach last wrapped paragraph");
        assert!(
            ((last_top + last_h) - vh).abs() <= 0.5,
            "last paragraph bottom ({}) should sit flush at viewport bottom ({vh})",
            last_top + last_h
        );
    }

    #[gpui::test]
    fn measured_refinement_anchors_top_line_and_pins_bottom_flick(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 560.0, 8.0, 20.0, 360.0));

        // 1. Scroll partway into line 2 so line 2 starts above viewport top,
        //    then simulate `shape_text` refining line 2 by +2 rows. Line 4's
        //    screen position must remain anchored!
        let (r2, old_extra2, lh, vh) = ed.read_with(cx, |e, _| {
            (
                e.display_row_of_line(2),
                e.wrap_extra_at(2),
                f32::from(e.line_height),
                f32::from(e.viewport_height),
            )
        });
        let initial_scroll = (r2 as f32 + 1.5) * lh;
        ed.update(cx, |e, _| e.active.scroll_offset = px(initial_scroll));
        let top4_before = ed.read_with(cx, |e, _| {
            simulate_layout(e)
                .into_iter()
                .find(|&(i, _, _)| i == 4)
                .unwrap()
                .1
        });
        ed.update(cx, |e, cx| {
            let pane = e.selected_pane;
            e.record_pane_wrap_measurements(pane, &[(2, (old_extra2 + 2) as u16)], lh, vh, cx);
        });
        let top4_after = ed.read_with(cx, |e, _| {
            simulate_layout(e)
                .into_iter()
                .find(|&(i, _, _)| i == 4)
                .unwrap()
                .1
        });
        assert!(
            (top4_after - top4_before).abs() <= 0.05,
            "refining a partially-scrolled-off top line must anchor lines below (before={top4_before}, after={top4_after})"
        );

        // 2. Single giant flick to bottom, followed by `shape_text` measuring a
        //    bottom line 2 rows taller than estimated: `scroll_pinned_bottom`
        //    must advance scroll to the new exact bottom.
        ed.update(cx, |e, _| wheel_headless(e, -10_000.0));
        let old_extra_44 = ed.read_with(cx, |e, _| e.wrap_extra_at(44));
        ed.update(cx, |e, cx| {
            let pane = e.selected_pane;
            e.record_pane_wrap_measurements(pane, &[(44, (old_extra_44 + 2) as u16)], lh, vh, cx);
        });
        let (scroll, max_scroll, laid_out) = ed.read_with(cx, |e, _| {
            (
                f32::from(e.active.scroll_offset),
                e.max_scroll_offset(vh),
                simulate_layout(e),
            )
        });
        assert!(
            (scroll - max_scroll).abs() <= 0.5,
            "bottom flick should follow measured growth to new max_scroll ({scroll} vs {max_scroll})"
        );
        let &(_, last_top, last_h) = laid_out.last().unwrap();
        assert!(((last_top + last_h) - vh).abs() <= 0.5);
    }

    #[gpui::test]
    fn toggling_word_wrap_off_clamps_scroll_cleanly(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 560.0, 8.0, 20.0, 360.0));

        ed.update(cx, |e, _| {
            for _ in 0..80 {
                wheel_headless(e, -40.0);
            }
        });
        let wrapped_scroll = ed.read_with(cx, |e, _| f32::from(e.active.scroll_offset));

        // Disable word-wrap and re-sync + clamp.
        ed.update(cx, |e, cx| {
            let pane = e.selected_pane;
            e.word_wrap = false;
            e.sync_pane_wrap(pane, false, 560.0, 8.0, 14.0, 4);
            e.record_pane_wrap_measurements(pane, &[], 20.0, 360.0, cx);
        });

        let (unwrapped_scroll, unwrapped_max, line_count, laid_out) = ed.read_with(cx, |e, _| {
            (
                f32::from(e.active.scroll_offset),
                e.max_scroll_offset(360.0),
                e.active.buffer.line_count(),
                simulate_layout(e),
            )
        });
        assert!(
            unwrapped_scroll < wrapped_scroll - 100.0,
            "unwrapped scroll ({unwrapped_scroll}) should clamp well below wrapped scroll ({wrapped_scroll})"
        );
        assert!((unwrapped_scroll - unwrapped_max).abs() <= 0.5);
        assert_eq!(laid_out.last().unwrap().0, line_count - 1);
    }

    #[gpui::test]
    fn folded_wrapped_buffer_scrolls_to_exact_bottom(cx: &mut TestAppContext) {
        let (ed, _file) = open_readme_headless(cx);
        ed.update(cx, |e, _| seed_wrap(e, 560.0, 8.0, 20.0, 360.0));
        let full_visual = ed.read_with(cx, |e, _| e.display_line_count());

        // Fold lines 8..18 (the heavily wrapped "What's in it" bullet list).
        ed.update(cx, |e, cx| {
            e.run_script_blocking("(fold-lines 8 18)", cx);
        });
        let folded_visual = ed.read_with(cx, |e, _| e.display_line_count());
        assert!(
            full_visual - folded_visual > 15,
            "folding wrapped bullets should remove both logical and wrapped rows (full={full_visual}, folded={folded_visual})"
        );

        ed.update(cx, |e, _| {
            for _ in 0..80 {
                wheel_headless(e, -40.0);
            }
        });

        let (logical_lines, laid_out, vh) = ed.read_with(cx, |e, _| {
            (
                e.active.buffer.line_count(),
                simulate_layout(e),
                f32::from(e.viewport_height),
            )
        });
        let &(last_idx, last_top, last_h) = laid_out.last().expect("lines laid out");
        assert_eq!(last_idx, logical_lines - 1);
        assert!(
            ((last_top + last_h) - vh).abs() <= 0.5,
            "folded wrapped buffer should land flush at bottom (bottom={}, vh={vh})",
            last_top + last_h
        );
    }

    #[gpui::test]
    fn windowed_readme_end_of_buffer_and_wheel_work_in_gpui_window(cx: &mut TestAppContext) {
        // Real GPUI window paint + key dispatch (`alt->`) + wheel scroll at a
        // 640x420 window where README.md overflows even in headless NoopTextSystem.
        let (ed, vcx, _file) = open_readme_sized(cx, 640.0, 420.0);
        window_press(&ed, vcx, "alt->");
        paint_editor(&ed, vcx);

        let (scroll_end, last_bottom, vh) = ed.read_with(vcx, |e, _| {
            let last = e.lines.last().expect("lines painted at EOF");
            (
                f32::from(e.active.scroll_offset),
                f32::from(last.top + last.height),
                f32::from(e.viewport_height),
            )
        });
        assert!(scroll_end > 0.0, "M-> must scroll down in 420px window");
        assert!(
            (last_bottom - vh).abs() <= 2.0,
            "M-> must land last line flush at bottom (last_bottom={last_bottom}, vh={vh})"
        );

        wheel_window(&ed, vcx, 40.0);
        paint_editor(&ed, vcx);
        let scroll_up = ed.read_with(vcx, |e, _| f32::from(e.active.scroll_offset));
        assert!(
            ((scroll_end - scroll_up) - 40.0).abs() <= 2.0,
            "wheel up should scroll cleanly by 40px ({scroll_end} -> {scroll_up})"
        );
    }
}
