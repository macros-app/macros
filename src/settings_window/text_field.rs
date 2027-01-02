//! Single-line text field model and hit-testing geometry for the Settings window.

use super::FieldId;

/// Width (px) of the vertical blinking caret inside Settings text fields.
pub(super) const TEXT_FIELD_CARET_W: f32 = 1.5;

/// Minimal single-line text field buffer with char-indexed caret, optional
/// selection anchor, and horizontal pixel scroll offset.
#[derive(Debug, Clone, Default)]
pub(crate) struct TextFieldState {
    pub text: String,
    /// Caret position in Unicode scalar values (`0..=text.chars().count()`).
    pub cursor: usize,
    /// Optional selection anchor in Unicode scalar values. When `Some(a)` and
    /// `a != cursor`, the range `a.min(cursor)..a.max(cursor)` is selected.
    pub selection_anchor: Option<usize>,
    /// Horizontal viewport scroll offset in pixels (`>= 0.0`).
    pub scroll_x: f32,
}

/// Measured geometry of a rendered Settings text field, captured during
/// `prepaint` so mouse clicks and drags map accurately to character indices
/// and scroll smoothly when dragging past the visible edges.
#[derive(Debug, Clone, Default)]
pub(crate) struct TextFieldLayout {
    pub origin_x: f32,
    pub inner_width: f32,
    pub scroll_x: f32,
    /// Caret X offset (in pixels from text origin) for each char index `0..=len`.
    pub char_x_offsets: Vec<f32>,
}

/// Compute the horizontal scroll offset (`>= 0.0`) that keeps a caret at
/// `caret_x` (with width `caret_width`) visible inside `viewport_width`,
/// moving `prev_scroll` only as far as needed.
pub(super) fn compute_text_field_scroll_x(
    prev_scroll: f32,
    caret_x: f32,
    text_width: f32,
    viewport_width: f32,
    caret_width: f32,
) -> f32 {
    if viewport_width <= 0.0 {
        return 0.0;
    }
    let max_scroll = (text_width + caret_width - viewport_width).max(0.0);
    let mut scroll = prev_scroll.clamp(0.0, max_scroll);
    if caret_x < scroll {
        scroll = caret_x;
    } else if caret_x + caret_width > scroll + viewport_width {
        scroll = caret_x + caret_width - viewport_width;
    }
    scroll.clamp(0.0, max_scroll)
}

/// Find the char boundary index (`0..offsets.len()`) whose pixel X offset is
/// closest to `target_x`.
pub(super) fn closest_char_for_x(offsets: &[f32], target_x: f32) -> usize {
    if offsets.len() <= 1 || target_x <= 0.0 {
        return 0;
    }
    let last = offsets.len() - 1;
    if target_x >= offsets[last] {
        return last;
    }
    let mut best_idx = 0;
    let mut best_dist = (offsets[0] - target_x).abs();
    for (idx, &x) in offsets.iter().enumerate().skip(1) {
        let dist = (x - target_x).abs();
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    best_idx
}

/// Whether `id` is a masked password field (disables Cmd+C / Cmd+X copy/cut).
pub(super) fn is_masked_field(id: &FieldId) -> bool {
    matches!(
        id,
        FieldId::SecretsPassphrase
            | FieldId::SecretPassword
            | FieldId::SecretsNewPassphrase
            | FieldId::SecretsConfirmPassphrase
    )
}

impl TextFieldState {
    pub fn new(text: impl Into<String>) -> Self {
        let text: String = text
            .into()
            .chars()
            .filter(|&c| !crate::util::is_line_break(c))
            .collect();
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            selection_anchor: None,
            scroll_x: 0.0,
        }
    }

    fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor?;
        if anchor == self.cursor {
            None
        } else {
            Some((anchor.min(self.cursor), anchor.max(self.cursor)))
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection_range()?;
        let b0 = self.byte_index(start);
        let b1 = self.byte_index(end);
        Some(&self.text[b0..b1])
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            self.selection_anchor = None;
            return false;
        };
        let b0 = self.byte_index(start);
        let b1 = self.byte_index(end);
        self.text.replace_range(b0..b1, "");
        self.cursor = start;
        self.selection_anchor = None;
        true
    }

    pub fn set_cursor(&mut self, char_idx: usize, extend_selection: bool) {
        let target = char_idx.min(self.char_len());
        if extend_selection {
            self.selection_anchor.get_or_insert(self.cursor);
        } else {
            self.selection_anchor = None;
        }
        self.cursor = target;
    }

    pub fn select_all(&mut self) {
        let len = self.char_len();
        self.selection_anchor = (len > 0).then_some(0);
        self.cursor = len;
    }

    pub fn insert_str(&mut self, s: &str) {
        let clean: String = s
            .chars()
            .filter(|&c| !crate::util::is_line_break(c))
            .collect();
        if clean.is_empty() {
            return;
        }
        self.delete_selection();
        let idx = self.byte_index(self.cursor);
        self.text.insert_str(idx, &clean);
        self.cursor += clean.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_index(self.cursor);
        let start = self.byte_index(self.cursor - 1);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        let len = self.char_len();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self, extend_selection: bool) {
        if !extend_selection && let Some((start, _)) = self.selection_range() {
            self.cursor = start;
            self.selection_anchor = None;
            return;
        }
        let next = self.cursor.saturating_sub(1);
        self.set_cursor(next, extend_selection);
    }

    pub fn move_right(&mut self, extend_selection: bool) {
        if !extend_selection && let Some((_, end)) = self.selection_range() {
            self.cursor = end;
            self.selection_anchor = None;
            return;
        }
        let len = self.char_len();
        let next = (self.cursor + 1).min(len);
        self.set_cursor(next, extend_selection);
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.set_cursor(0, extend_selection);
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        let len = self.char_len();
        self.set_cursor(len, extend_selection);
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.scroll_x = 0.0;
    }
}
