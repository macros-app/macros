//! In-progress cell editing state, formula completion, and point-mode selection.

use unicode_segmentation::UnicodeSegmentation;

use super::view::Pos;
use crate::a1::cell_name;

/// The in-progress edit of one cell. The same text is shown in the cell and
/// in the formula bar; `in_bar` only says which one draws the caret.
#[derive(Debug, Clone, PartialEq)]
pub struct CellEdit {
    pub row: usize,
    pub col: usize,
    pub text: String,
    /// Caret byte offset into `text` (always a char boundary).
    pub caret: usize,
    /// The other end of a text selection (byte offset), when one is active:
    /// the selection runs between it and `caret`. Set by mouse drags and
    /// clicks in the formula bar and by Shift-arrows; any other caret motion
    /// clears it, and typing or deleting replaces what it covers.
    pub sel_anchor: Option<usize>,
    /// The cell's value when the edit began — restored by `C-g`.
    pub original: String,
    pub in_bar: bool,
    /// The function-name dropdown while typing a formula, if open.
    pub completion: Option<FormulaCompletion>,
    /// The text the dropdown was dismissed (Escape) at: it stays closed
    /// until the text changes.
    pub completion_dismissed: Option<String>,
    /// Point mode: the reference the arrow keys are steering, inserted at
    /// `span` in `text` (see [`CellEdit::point_eligible`]).
    pub point: Option<PointRef>,
    /// Whether the arrow keys may point (Excel's Enter mode): set by typing
    /// or deleting, cleared by moving the caret (Edit mode), so arrowing
    /// back through `=1*(2` moves the caret rather than inserting `C3`.
    pub arrows_point: bool,
}

/// The LSP-style dropdown of function names for the partial name before the
/// caret (`=SU|` offers `SUM`, `SUMIF`, …).
#[derive(Debug, Clone, PartialEq)]
pub struct FormulaCompletion {
    /// Byte offset in the edit text where the partial name starts.
    pub start: usize,
    /// Matching function names, upper case, sorted.
    pub names: Vec<String>,
    pub selected: usize,
}

/// A reference inserted by pointing (arrows or a click) while typing a
/// formula: where it sits in the text and the cells it names.
#[derive(Debug, Clone, PartialEq)]
pub struct PointRef {
    pub span: std::ops::Range<usize>,
    /// The fixed corner (moves with plain arrows; stays put with Shift).
    pub anchor: Pos,
    /// The moving corner.
    pub at: Pos,
}

impl CellEdit {
    /// Whether a reference may be pointed in at the caret (a click on a
    /// cell inserts one): a formula whose caret sits right after an
    /// operator, `(`, `,`, or `=` — or at the end of a reference pointing
    /// just inserted. The arrows also need [`Self::arrows_point`].
    pub fn point_eligible(&self) -> bool {
        if !self.text.starts_with('=') {
            return false;
        }
        if let Some(p) = &self.point
            && p.span.end == self.caret
        {
            return true;
        }
        self.text[..self.caret]
            .trim_end()
            .chars()
            .next_back()
            .is_some_and(|c| "=(,+-*/^&<>:;".contains(c))
    }

    /// Whether the arrow keys should point at cells rather than move the
    /// caret: [`Self::point_eligible`], unless the caret was moved there.
    pub fn arrows_point(&self) -> bool {
        self.arrows_point && self.point_eligible()
    }

    /// Insert (or replace the pointed) reference text for `anchor`..`at`.
    pub fn set_point(&mut self, anchor: Pos, at: Pos) {
        let text = if anchor == at {
            cell_name(at.0, at.1)
        } else {
            let (r0, r1) = (anchor.0.min(at.0), anchor.0.max(at.0));
            let (c0, c1) = (anchor.1.min(at.1), anchor.1.max(at.1));
            format!("{}:{}", cell_name(r0, c0), cell_name(r1, c1))
        };
        self.sel_anchor = None;
        let span = match &self.point {
            Some(p) if p.span.end == self.caret => p.span.clone(),
            _ => self.caret..self.caret,
        };
        self.text.replace_range(span.clone(), &text);
        let end = span.start + text.len();
        self.caret = end;
        self.point = Some(PointRef {
            span: span.start..end,
            anchor,
            at,
        });
        self.arrows_point = true;
    }
    pub fn new(row: usize, col: usize, original: &str, text: String, caret_at_end: bool) -> Self {
        let caret = if caret_at_end { text.len() } else { 0 };
        Self {
            row,
            col,
            caret,
            sel_anchor: None,
            original: original.to_string(),
            in_bar: false,
            completion: None,
            completion_dismissed: None,
            point: None,
            // Typing a fresh entry can point straight away; opening a
            // cell's existing text starts in Edit mode.
            arrows_point: text != original,
            text,
        }
    }

    pub fn insert(&mut self, s: &str) {
        self.arrows_point = true;
        self.delete_selection();
        self.text.insert_str(self.caret, s);
        self.caret += s.len();
    }

    /// The selected byte range, when the selection covers anything.
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        let a = self.sel_anchor?;
        if a > self.text.len() || !self.text.is_char_boundary(a) || a == self.caret {
            return None;
        }
        Some(a.min(self.caret)..a.max(self.caret))
    }

    /// The selected text, when anything is selected.
    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|r| &self.text[r])
    }

    /// Delete the selected text (the caret lands where it was). Returns
    /// whether anything was selected.
    pub fn delete_selection(&mut self) -> bool {
        let sel = self.selection();
        self.sel_anchor = None;
        let Some(r) = sel else {
            return false;
        };
        self.text.replace_range(r.clone(), "");
        self.caret = r.start;
        true
    }

    /// Select the whole text, caret at the end.
    pub fn select_all(&mut self) {
        self.arrows_point = false;
        self.sel_anchor = Some(0);
        self.caret = self.text.len();
    }

    /// Select the word (or run of non-word chars) around char index `chars`.
    pub fn select_word_at(&mut self, chars: usize) {
        self.arrows_point = false;
        let at = self
            .text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i);
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let kind = self.text[at..]
            .chars()
            .next()
            .or_else(|| self.text[..at].chars().next_back())
            .map(word);
        let Some(kind) = kind else {
            return;
        };
        let start = self.text[..at]
            .char_indices()
            .rev()
            .find(|&(_, c)| word(c) != kind)
            .map_or(0, |(i, c)| i + c.len_utf8());
        let end = self.text[at..]
            .char_indices()
            .find(|&(_, c)| word(c) != kind)
            .map_or(self.text.len(), |(i, _)| at + i);
        self.sel_anchor = Some(start);
        self.caret = end;
    }

    /// Run caret motion `f`, extending the selection to where it lands
    /// (Shift-arrows) instead of clearing it.
    pub fn select_with(&mut self, f: impl FnOnce(&mut Self)) {
        let anchor = self.sel_anchor.unwrap_or(self.caret);
        f(self);
        self.sel_anchor = Some(anchor);
    }

    /// Move the caret to char index `chars` (clamped), extending the
    /// selection: a mouse drag.
    pub fn extend_to_chars(&mut self, chars: usize) {
        self.select_with(|e| e.set_caret_chars(chars));
    }

    /// Move the caret `delta` chars (clamped), extending the selection: the
    /// formula bar scrolling under a drag held past its edge.
    pub fn extend_by_chars(&mut self, delta: isize) {
        let at = self.text[..self.caret].chars().count() as isize;
        self.extend_to_chars((at + delta).max(0) as usize);
    }

    fn prev_boundary(&self) -> usize {
        self.text[..self.caret]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self) -> usize {
        self.text[self.caret..]
            .graphemes(true)
            .next()
            .map_or(self.caret, |g| self.caret + g.len())
    }

    /// Start of the word before the caret (skipping any whitespace first).
    fn word_back(&self) -> usize {
        let before = &self.text[..self.caret];
        let trimmed = before.trim_end_matches(|c: char| !c.is_alphanumeric());
        trimmed
            .char_indices()
            .rev()
            .find(|&(_, c)| !c.is_alphanumeric())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    /// End of the word after the caret (skipping any non-word chars first).
    fn word_forward(&self) -> usize {
        let after = &self.text[self.caret..];
        let skip = after.len()
            - after
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .len();
        let rest = &after[skip..];
        let word = rest
            .char_indices()
            .find(|&(_, c)| !c.is_alphanumeric())
            .map_or(rest.len(), |(i, _)| i);
        self.caret + skip + word
    }

    pub fn backspace(&mut self) {
        self.arrows_point = true;
        if self.delete_selection() {
            return;
        }
        let start = self.prev_boundary();
        self.text.replace_range(start..self.caret, "");
        self.caret = start;
    }

    pub fn delete(&mut self) {
        self.arrows_point = true;
        if self.delete_selection() {
            return;
        }
        let end = self.next_boundary();
        self.text.replace_range(self.caret..end, "");
    }

    pub fn left(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self.prev_boundary();
    }

    pub fn right(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self.next_boundary();
    }

    pub fn home(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = 0;
    }

    pub fn end(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self.text.len();
    }

    pub fn word_left(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self.word_back();
    }

    pub fn word_right(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self.word_forward();
    }

    /// `C-w`: delete the word before the caret.
    pub fn kill_word_back(&mut self) {
        self.arrows_point = true;
        if self.delete_selection() {
            return;
        }
        let start = self.word_back();
        self.text.replace_range(start..self.caret, "");
        self.caret = start;
    }

    /// `C-u`: delete everything before the caret.
    pub fn kill_to_start(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = true;
        self.text.replace_range(..self.caret, "");
        self.caret = 0;
    }

    /// `C-k`: delete everything after the caret.
    pub fn kill_to_end(&mut self) {
        self.sel_anchor = None;
        self.arrows_point = true;
        self.text.truncate(self.caret);
    }

    /// Place the caret at char index `chars` (clamped), for clicks.
    pub fn set_caret_chars(&mut self, chars: usize) {
        self.sel_anchor = None;
        self.arrows_point = false;
        self.caret = self
            .text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i);
    }
}
