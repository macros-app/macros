//! Display-to-buffer coordinate mapping for hidden (`overlay-hide`) ranges and ghost text.

use std::ops::Range;

use gpui::{Pixels, TextRun};

use super::WrappedLine;

/// A shaped, positioned line, cached after paint so the editor can do
/// hit-testing (mouse), IME bounds queries, and vertical cursor motion without
/// re-shaping. Only the currently visible lines are cached.
pub struct LineLayout {
    /// The shaped, soft-wrapped line. When word-wrap is off it has no wrap
    /// boundaries (a single visual row); when on it may span several rows.
    /// Shaped over the *display* text — `overlay-hide` byte ranges (`holes`) are
    /// spliced out before shaping, so indices into `wrapped` are display indices.
    pub wrapped: WrappedLine,
    /// Y offset of this line relative to the element's origin (already adjusted
    /// for the scroll position, so it may be negative for the top line).
    pub top: Pixels,
    /// Byte range of the line in the buffer (line break excluded).
    pub range: Range<usize>,
    /// Hidden byte ranges within this line, relative to `range.start`, sorted and
    /// non-overlapping (from `overlay-hide`). Empty for the common case, where the
    /// display text equals the buffer text and the maps below are the identity.
    pub holes: Vec<(usize, usize)>,
    /// Virtual left indent (px) the line text is shifted by (`set-line-indent`,
    /// the Org indent look). Subtracted from a click's x before hit-testing.
    pub indent: Pixels,
    /// Painted height of this line (rows it occupies × line height). Equals the
    /// shaped height for ordinary lines, but for a scaled heading it's the full
    /// reserved block — so click hit-testing matches what was painted.
    pub height: Pixels,
    /// Vertical offset from `top` at which the glyphs are painted, to center a
    /// scaled heading in its taller reserved block. Zero for ordinary lines.
    pub content_dy: Pixels,
    /// Ghost text spliced *into* the display text (the inverse of `holes`):
    /// `(display index it was inserted at, its byte length)`. The insertion
    /// point is where point sits, so the cursor renders before the ghost.
    pub ghost: Option<(usize, usize)>,
}

impl LineLayout {
    /// Buffer offset (relative to the line start) → index into the display text.
    pub fn to_display(&self, rel: usize) -> usize {
        ghost_to_display(to_display(rel, &self.holes), self.ghost)
    }
    /// Index into the display text → buffer offset (relative to the line start).
    // Named to pair with `to_display`, not a `From`-style constructor.
    #[allow(clippy::wrong_self_convention)]
    pub fn from_display(&self, disp: usize) -> usize {
        from_display(ghost_from_display(disp, self.ghost), &self.holes)
    }
}

/// Shift a display index past ghost text inserted at `(at, len)`. An index at
/// exactly `at` does NOT shift — that's point itself, which renders before the
/// ghost; everything after it moves right by the ghost's length.
pub(super) fn ghost_to_display(disp: usize, ghost: Option<(usize, usize)>) -> usize {
    match ghost {
        Some((at, len)) if disp > at => disp + len,
        _ => disp,
    }
}

/// The display index past the end of a line whose real text ends at display
/// index `end`, with ghost text `(at, len)` spliced in at or before it.
pub(super) fn display_end(end: usize, ghost: Option<(usize, usize)>) -> usize {
    match ghost {
        Some((at, len)) if at <= end => end + len,
        _ => end,
    }
}

/// Inverse of [`ghost_to_display`]: an index inside the ghost text collapses to
/// its insertion point (a click on the suggestion lands at point).
pub(super) fn ghost_from_display(disp: usize, ghost: Option<(usize, usize)>) -> usize {
    match ghost {
        Some((at, len)) if disp > at => disp.saturating_sub(len).max(at),
        _ => disp,
    }
}

/// Map a line-relative buffer offset to its index in the display text, where the
/// byte ranges in `holes` have been removed. An offset inside a hole clamps to
/// that hole's start. `holes` must be sorted and non-overlapping.
pub(super) fn to_display(rel: usize, holes: &[(usize, usize)]) -> usize {
    let mut removed = 0;
    for &(hs, he) in holes {
        if rel <= hs {
            break;
        }
        if rel < he {
            return hs - removed;
        }
        removed += he - hs;
    }
    rel - removed
}

/// Inverse of [`to_display`]: a display-text index back to a line-relative buffer
/// offset (landing just past any hole it sits at).
pub(super) fn from_display(disp: usize, holes: &[(usize, usize)]) -> usize {
    let mut removed = 0;
    for &(hs, he) in holes {
        if disp < hs - removed {
            break;
        }
        removed += he - hs;
    }
    disp + removed
}

/// The line text with `holes` (line-relative byte ranges) spliced out.
pub(super) fn remove_holes(text: &str, holes: &[(usize, usize)]) -> String {
    if holes.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for &(hs, he) in holes {
        if hs > pos {
            out.push_str(&text[pos..hs]);
        }
        pos = he.max(pos);
    }
    if pos < text.len() {
        out.push_str(&text[pos..]);
    }
    out
}

/// Shorten the per-line `TextRun`s so they cover the display text instead of the
/// full buffer line: each run loses the bytes it shares with a hole, and a run
/// fully inside a hole is dropped. Runs are in buffer-line order.
pub(super) fn punch_runs(runs: Vec<TextRun>, holes: &[(usize, usize)]) -> Vec<TextRun> {
    if holes.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len());
    let mut pos = 0;
    for mut r in runs {
        let (start, end) = (pos, pos + r.len);
        pos = end;
        let mut overlap = 0;
        for &(hs, he) in holes {
            let (os, oe) = (hs.max(start), he.min(end));
            if oe > os {
                overlap += oe - os;
            }
        }
        if r.len > overlap {
            r.len -= overlap;
            out.push(r);
        }
    }
    out
}

/// Splice a run for ghost text into the display-text `runs` at display index
/// `at` (the inverse of `punch_runs`): the run covering `at` is split, and the
/// ghost's own run inserted between the halves. Runs must already cover the
/// ghost-less display text (holes punched).
pub(super) fn inject_ghost_run(runs: Vec<TextRun>, at: usize, ghost_run: TextRun) -> Vec<TextRun> {
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    let mut inserted = false;
    for mut r in runs {
        let start = pos;
        pos += r.len;
        if !inserted && at <= start {
            out.push(ghost_run.clone());
            inserted = true;
        }
        if !inserted && at < pos {
            let mut head = r.clone();
            head.len = at - start;
            r.len -= head.len;
            out.push(head);
            out.push(ghost_run.clone());
            inserted = true;
        }
        out.push(r);
    }
    if !inserted {
        out.push(ghost_run); // at end of line (or an empty line)
    }
    out
}

/// Byte offset within `text` of character column `col`, clamped to the text's
/// length (a column past the end lands at the end). Maps a block-Visual
/// rectangle's columns to per-line byte ranges for highlighting.
pub(super) fn char_col_byte_in(text: &str, col: usize) -> usize {
    text.char_indices()
        .nth(col)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}
