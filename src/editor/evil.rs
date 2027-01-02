//! Evil (modal editing) + search/ex-command methods for [`Editor`].

use regex::Regex;

use super::*;

/// A block-wise Visual rectangle: rows `top..=bottom` (0-based lines) and
/// character columns `left..=right` (inclusive, vim semantics).
#[derive(Clone, Copy, Debug)]
struct BlockRect {
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
}

impl BlockRect {
    fn rows(self) -> std::ops::RangeInclusive<usize> {
        self.top..=self.bottom
    }
}

impl Editor {
    /// Whether Vim (evil) modal editing is on — not plain Emacs keys and not
    /// Helix, which reuses the state machine but has no Vim registers or marks.
    pub(super) fn vim_active(&self) -> bool {
        self.evil != EvilState::Disabled && !self.modal_helix
    }

    /// Leave Helix behind when switching modal styles: `modal_helix` steers
    /// EVERY keymap lookup (see `evil_keymap`), and Helix's extra selections
    /// don't survive the switch.
    fn leave_helix(&mut self, cx: &mut Context<Self>) {
        if self.modal_helix {
            self.modal_helix = false;
            self.mode_line_slots.remove("helix-select");
            if self.has_extra_cursors() {
                self.mc_clear(cx);
            }
        }
    }

    /// True in Normal/Visual, where plain keys are commands (not self-insert).
    pub(super) fn evil_intercepts(&self) -> bool {
        matches!(
            self.evil,
            EvilState::Normal | EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
        )
    }

    /// The keymap name plain keys resolve against in the current evil state.
    /// Under Helix the selection-first bindings live in a single `helix-normal`
    /// map — Helix keeps selections in Normal instead of a separate Visual state.
    pub(super) fn evil_keymap(&self) -> &'static str {
        if self.modal_helix {
            return "helix-normal";
        }
        match self.evil {
            EvilState::Visual => "evil-visual",
            EvilState::VisualLine => "evil-visual-line",
            EvilState::VisualBlock => "evil-visual-block",
            _ => "evil-normal",
        }
    }

    /// The keymap consulted for chords while in Insert state (e.g. Escape →
    /// Normal). Helix and evil keep separate insert maps so each owns its Escape.
    pub(super) fn evil_insert_keymap(&self) -> &'static str {
        if self.modal_helix {
            "helix-insert"
        } else {
            "evil-insert"
        }
    }

    /// Keymap-name prefix for special-buffer (magit/dired/…) modal overlays: the
    /// active style's Normal map, scoped per major mode as `<prefix>:<major>`.
    /// Lets Helix overlay its own collection bindings on read-only buffers, just
    /// like evil-collection does, instead of inheriting evil's.
    pub(super) fn modal_collection_prefix(&self) -> &'static str {
        if self.modal_helix {
            "helix-normal"
        } else {
            "evil-normal"
        }
    }

    /// Whether the `"auto"` cursor style should be a block: always, except in
    /// evil insert mode (a bar signals insertion, the vim convention). With evil
    /// disabled this is a plain block — matching the default cursor shape.
    pub fn wants_block_cursor(&self) -> bool {
        !matches!(self.evil, EvilState::Insert)
    }

    /// Abbreviated Emacs-evil-style modal state indicator (`<N>`, `<I>`, `<V>`,
    /// `<L>`, `<B>`, `<S>`) and its theme face, shown in the classic bottom mode line.
    /// `None` when modal editing is disabled (plain Emacs keys).
    pub fn evil_mode_indicator(&self) -> Option<(&'static str, &'static str)> {
        if self.evil == EvilState::Disabled {
            return None;
        }
        if self.modal_helix {
            return Some(match self.evil {
                EvilState::Disabled => unreachable!(),
                EvilState::Insert => ("<I>", "evil-insert"),
                EvilState::Visual => ("<V>", "evil-visual"),
                EvilState::VisualLine => ("<L>", "evil-visual"),
                EvilState::VisualBlock => ("<B>", "evil-visual"),
                EvilState::Normal => {
                    if self.mode_line_slots.contains_key("helix-select") {
                        ("<S>", "evil-visual")
                    } else {
                        ("<N>", "evil-normal")
                    }
                }
            });
        }
        Some(match self.evil {
            EvilState::Disabled => unreachable!(),
            EvilState::Normal => ("<N>", "evil-normal"),
            EvilState::Insert => ("<I>", "evil-insert"),
            EvilState::Visual => ("<V>", "evil-visual"),
            EvilState::VisualLine => ("<L>", "evil-visual"),
            EvilState::VisualBlock => ("<B>", "evil-visual"),
        })
    }

    /// Structured modal badge for the top pane header: `(full, medium, short,
    /// tooltip, face)`. `None` when modal editing is disabled.
    pub fn evil_mode_badge(
        &self,
    ) -> Option<(
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    )> {
        if self.evil == EvilState::Disabled {
            return None;
        }
        if self.modal_helix {
            return Some(match self.evil {
                EvilState::Disabled => unreachable!(),
                EvilState::Insert => ("INSERT", "INS", "I", "Helix Insert Mode", "evil-insert"),
                EvilState::Visual => ("VISUAL", "VIS", "V", "Helix Visual Mode", "evil-visual"),
                EvilState::VisualLine => (
                    "V-LINE",
                    "LINE",
                    "L",
                    "Helix Visual Line Mode",
                    "evil-visual",
                ),
                EvilState::VisualBlock => (
                    "V-BLOCK",
                    "BLK",
                    "B",
                    "Helix Visual Block Mode",
                    "evil-visual",
                ),
                EvilState::Normal => {
                    if self.mode_line_slots.contains_key("helix-select") {
                        ("SELECT", "SEL", "S", "Helix Select Mode", "evil-visual")
                    } else {
                        ("NORMAL", "NOR", "N", "Helix Normal Mode", "evil-normal")
                    }
                }
            });
        }
        Some(match self.evil {
            EvilState::Disabled => unreachable!(),
            EvilState::Normal => ("NORMAL", "NOR", "N", "Evil Normal Mode", "evil-normal"),
            EvilState::Insert => ("INSERT", "INS", "I", "Evil Insert Mode", "evil-insert"),
            EvilState::Visual => ("VISUAL", "VIS", "V", "Evil Visual Mode", "evil-visual"),
            EvilState::VisualLine => (
                "V-LINE",
                "LINE",
                "L",
                "Evil Visual Line Mode",
                "evil-visual",
            ),
            EvilState::VisualBlock => (
                "V-BLOCK",
                "BLK",
                "B",
                "Evil Visual Block Mode",
                "evil-visual",
            ),
        })
    }

    pub(super) fn evil_enable(&mut self, cx: &mut Context<Self>) {
        // Or `(evil-mode)` from Helix silently keeps the Helix keymaps (and
        // the Helix banner).
        self.leave_helix(cx);
        self.evil = EvilState::Normal;
        self.active.mark_active = false;
        cx.notify();
    }

    /// Enter Helix modal editing: reuse the Normal/Insert state machine but route
    /// keys through the `helix-*` keymaps (see [`Self::evil_keymap`]).
    pub(super) fn helix_enable(&mut self, cx: &mut Context<Self>) {
        self.modal_helix = true;
        self.evil = EvilState::Normal;
        self.active.mark_active = false;
        self.mode_line_slots.remove("helix-select");
        self.echo("Helix mode enabled", cx);
        cx.notify();
    }

    /// Leave Helix modal editing — back to plain Emacs keys.
    pub(super) fn helix_disable(&mut self, cx: &mut Context<Self>) {
        self.modal_helix = false;
        self.evil = EvilState::Disabled;
        self.mode_line_slots.remove("helix-select");
        if self.has_extra_cursors() {
            self.mc_clear(cx);
        }
        self.echo("Helix mode disabled", cx);
        cx.notify();
    }

    /// Escape from Insert back to Helix Normal. Unlike [`Self::evil_normal_state`]
    /// this keeps any secondary cursors (so `c`/`i`/`a` across several selections
    /// leave you with one cursor per selection, the Helix way) and does not nudge
    /// the cursor left (Helix has no Insert-exit nudge).
    pub(super) fn helix_normal_state(&mut self, cx: &mut Context<Self>) {
        self.evil = EvilState::Normal;
        self.active.mark_active = false;
        cx.notify();
    }

    pub(super) fn evil_normal_state(&mut self, cx: &mut Context<Self>) {
        let was_insert = matches!(self.evil, EvilState::Insert);
        if was_insert {
            let p = self.point();
            self.set_auto_mark('^', p);
        }
        self.evil = EvilState::Normal;
        // One insert session (with the command that opened it: `cw`, `o`, …)
        // undoes as one step, as in Vim.
        if was_insert {
            // Esc closes the completion popup with Insert (vim); a popup left
            // up would still catch Enter/Tab — e.g. swallow a `:w<RET>`.
            self.completion_popup = None;
            self.squash_insert_session();
            // `".` — the text typed in the session.
            let typed = std::mem::take(&mut self.vim.insert_acc);
            self.vim.registers.set('.', &typed, false);
        }
        // Collapse any block-insert cursors (vim leaves a single cursor after a
        // blockwise `I`/`A` once you press Escape). No-op without extras.
        if self.has_extra_cursors() {
            self.mc_clear(cx);
        }
        // Leaving visual/insert clears any selection (vim's Escape behaviour).
        self.active.mark_active = false;
        // Vim nudges the cursor one column left when leaving Insert (the caret
        // sat *after* the last typed char), but not past the line's start.
        let mut point = self.point();
        if was_insert {
            let line_start = self.active.buffer.line_range_at(point).start;
            if point > line_start {
                point = self.active.buffer.prev_grapheme(point);
            }
        }
        self.collapse_to(point);
        cx.notify();
    }

    pub(super) fn evil_insert_state(&mut self, cx: &mut Context<Self>) {
        self.evil = EvilState::Insert;
        self.vim.insert_acc.clear();
        self.active.mark_active = false;
        self.mode_line_slots.remove("helix-select");
        cx.notify();
    }

    pub(super) fn evil_visual_state(&mut self, cx: &mut Context<Self>) {
        self.evil = EvilState::Visual;
        // Anchor the selection at point; motions extend it (mark is active).
        self.active.mark_active = true;
        cx.notify();
    }

    /// Vim line-wise Visual (`V`). Like [`Self::evil_visual_state`] but the
    /// selection is always rounded out to whole lines by [`Self::visual_region`],
    /// so `d`/`y` operate line-wise and `j`/`k` extend the selection a line at a
    /// time.
    pub(super) fn evil_visual_line_state(&mut self, cx: &mut Context<Self>) {
        self.evil = EvilState::VisualLine;
        self.active.mark_active = true;
        cx.notify();
    }

    /// Block insert (`I`, `at_eol` false) / append (`A`, `at_eol` true) over a
    /// Visual selection: drop a cursor at the start (or end) of every selected
    /// line and switch to Insert. Typed text, Enter, and Backspace replicate to
    /// every cursor via the multiple-cursors machinery, so one edit lands on all
    /// lines — vim's blockwise `I`/`A`. Escape (→ [`Self::evil_normal_state`])
    /// collapses the cursors back to one.
    pub(super) fn evil_visual_insert(&mut self, at_eol: bool, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            self.evil_normal_state(cx);
            return;
        }
        let region = self.visual_region();
        let first = self.active.buffer.line_index_at_byte(region.start);
        // `region.end` is the start of the line after the last selected line
        // (line-wise); step back one byte to land on the last selected line.
        let last_byte = region.end.saturating_sub(1).max(region.start);
        let last = self.active.buffer.line_index_at_byte(last_byte);

        // Primary cursor on the first line; a secondary cursor on each of the
        // rest.
        let positions: Vec<usize> = (first..=last)
            .map(|line| {
                let lr = self.active.buffer.line_range(line);
                if at_eol { lr.end } else { lr.start }
            })
            .collect();
        self.place_cursors(positions);
        self.evil_insert_state(cx);
    }

    /// Enter block-wise Visual (`C-v`). The two corners ride on
    /// `selected_range.start`/`.end` like the other visual states, so the usual
    /// motions move the cursor corner; the rectangle is derived on demand by
    /// [`Self::visual_block_rect`] and the renderer highlights only that column
    /// strip (not whole lines).
    pub(super) fn evil_visual_block_state(&mut self, cx: &mut Context<Self>) {
        self.evil = EvilState::VisualBlock;
        self.active.mark_active = true;
        cx.notify();
    }

    /// The block-wise Visual rectangle (see [`Self::visual_block_rect`]).
    fn block_rect(&self) -> Option<BlockRect> {
        let (top, bottom, left, right) = self.visual_block_rect()?;
        Some(BlockRect {
            top,
            bottom,
            left,
            right,
        })
    }

    /// The byte offset of character column `col` on each of the rectangle's
    /// rows, top-down (clamped to each row's end).
    fn block_column(&self, rect: BlockRect, col: usize) -> Vec<usize> {
        rect.rows()
            .map(|row| self.active.buffer.byte_at_char_column(row, col))
            .collect()
    }

    /// The byte span of the rectangle's columns on each row, top-down — empty
    /// on a row shorter than its left column.
    fn block_row_spans(&self, rect: BlockRect) -> Vec<Range<usize>> {
        let buf = &self.active.buffer;
        rect.rows()
            .map(|row| {
                let s = buf.byte_at_char_column(row, rect.left);
                let e = buf.byte_at_char_column(row, rect.right + 1);
                s..e.max(s)
            })
            .collect()
    }

    /// Edit every row's span with `replacement(span)`, bottom-up so earlier
    /// edits don't shift later rows' offsets, as one undo step.
    fn block_edit_rows(
        &mut self,
        rect: BlockRect,
        replacement: impl Fn(&Self, &Range<usize>) -> String,
    ) {
        self.begin_undo_group();
        for span in self.block_row_spans(rect).into_iter().rev() {
            if !span.is_empty() {
                let new = replacement(self, &span);
                self.edit(span, &new);
            }
        }
        self.end_undo_group();
    }

    /// Back to Normal with the cursor at the block's top-left.
    fn block_exit_to_top_left(&mut self, rect: BlockRect, cx: &mut Context<Self>) {
        let cursor = self.active.buffer.byte_at_char_column(rect.top, rect.left);
        self.collapse_to(cursor);
        self.evil_normal_state(cx);
    }

    /// The primary cursor at the first of `positions` and a secondary cursor
    /// at each of the rest. `collapse_to` clears the selection so the insert
    /// path replicates.
    fn place_cursors(&mut self, positions: impl IntoIterator<Item = usize>) {
        let mut positions = positions.into_iter();
        if let Some(first) = positions.next() {
            self.collapse_to(first);
            for p in positions {
                self.mc_add_cursor_at(p);
            }
        }
    }

    /// Block `I` (`append` false) / `A` (`append` true): drop a cursor at the
    /// block's left column (or just past its right column) on every row and
    /// switch to Insert, so typed text replicates down the column via the
    /// multiple-cursors machinery — vim's block-wise insert. Escape collapses the
    /// cursors back to one.
    pub(super) fn evil_block_insert(&mut self, append: bool, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            self.evil_normal_state(cx);
            return;
        }
        let Some(rect) = self.block_rect() else {
            return;
        };
        let col = if append { rect.right + 1 } else { rect.left };
        let positions = self.block_column(rect, col);
        self.place_cursors(positions);
        self.evil_insert_state(cx);
    }

    /// File a block's text like any yank/delete: the pending register (`"a`),
    /// the kill ring and the system clipboard — or nowhere for `"_`.
    fn save_block_kill(
        &mut self,
        kind: super::registers::KillKind,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let reg = self.take_kill_register();
        self.file_kill(kind, reg, text, false, cx);
    }

    /// Block `d`/`x`: delete the rectangle (columns `[left, right]` on every row),
    /// copy it to the kill ring + system clipboard, and return to Normal with the
    /// cursor at the block's top-left.
    pub(super) fn evil_block_delete(&mut self, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            self.evil_normal_state(cx);
            return;
        }
        let Some(rect) = self.block_rect() else {
            return;
        };
        let killed = self.block_text(rect);
        self.save_block_kill(super::registers::KillKind::Delete, killed, cx);
        self.block_edit_rows(rect, |_, _| String::new());
        self.block_exit_to_top_left(rect, cx);
    }

    /// Block `c`: delete the rectangle (like [`Self::evil_block_delete`]), then
    /// drop a cursor at the block's left column on every row and switch to
    /// Insert, so the replacement text lands on all rows at once — vim's
    /// block-wise change. Escape collapses the cursors back to one.
    pub(super) fn evil_block_change(&mut self, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            self.evil_normal_state(cx);
            return;
        }
        let Some(rect) = self.block_rect() else {
            return;
        };
        let killed = self.block_text(rect);
        self.save_block_kill(super::registers::KillKind::Delete, killed, cx);
        self.block_edit_rows(rect, |_, _| String::new());
        // Cursors are computed AFTER the deletes, so each row's left column is
        // its post-delete position.
        let positions = self.block_column(rect, rect.left);
        self.place_cursors(positions);
        self.evil_insert_state(cx);
    }

    /// Block `y`: copy the rectangle to the kill ring + system clipboard without
    /// removing it; the cursor returns to the block's top-left.
    pub(super) fn evil_block_yank(&mut self, cx: &mut Context<Self>) {
        let Some(rect) = self.block_rect() else {
            return;
        };
        let text = self.block_text(rect);
        self.save_block_kill(super::registers::KillKind::Yank, text, cx);
        self.block_exit_to_top_left(rect, cx);
    }

    /// Block `r<char>`: overwrite every char inside the rectangle (only the
    /// `[left, right]` columns of each row, rows shorter than `left` untouched),
    /// then return to Normal at the block's top-left.
    pub(super) fn evil_block_replace(&mut self, ch: &str, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            self.evil_normal_state(cx);
            return;
        }
        let Some(rect) = self.block_rect() else {
            return;
        };
        self.block_edit_rows(rect, |ed, span| {
            let buf = &ed.active.buffer;
            ch.repeat(buf.byte_to_char(span.end) - buf.byte_to_char(span.start))
        });
        self.block_exit_to_top_left(rect, cx);
    }

    /// Helix `p` (after) / `P` (before): paste the clipboard/kill-ring text at
    /// the end (start) of EVERY selection — a bare cursor counts as the char
    /// under it — and select what was pasted. Text ending in a newline pastes
    /// line-wise: on the line below (above) the selection.
    pub(super) fn helix_paste(&mut self, after: bool, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            return;
        }
        self.sync_clipboard_into_kill_ring(cx);
        let Some(text) = self.kill_ring.last().cloned() else {
            self.echo("Kill ring is empty", cx);
            return;
        };
        let linewise = text.ends_with('\n');
        let accessible = self.accessible();
        let buf = &self.active.buffer;
        let mut inserts: Vec<usize> = self
            .all_selections()
            .into_iter()
            .map(|(a, h)| {
                let (lo, hi) = if a == h {
                    let eol = buf.line_range_at(h).end.min(accessible.end);
                    (h, buf.next_grapheme(h).min(eol.max(h)).min(accessible.end))
                } else {
                    (a.min(h), a.max(h))
                };
                if linewise {
                    if after {
                        // Start of the line after the selection's last line
                        // (`hi` is exclusive, so a whole-line `x` selection
                        // already ends on that line start). Use `prev_grapheme`
                        // rather than `hi - 1` so a multibyte char never lands
                        // mid-codepoint.
                        let last = if hi > lo { buf.prev_grapheme(hi) } else { hi };
                        let lr = buf.line_range_at(last);
                        let line_end = lr.end.min(accessible.end);
                        if line_end < accessible.end {
                            // Past the whole line break (`\r\n` is one grapheme),
                            // clamped to the accessible (narrowed) region.
                            buf.next_grapheme(line_end).min(accessible.end)
                        } else {
                            accessible.end
                        }
                    } else {
                        buf.line_range_at(lo).start.max(accessible.start)
                    }
                } else if after {
                    hi
                } else {
                    lo
                }
            })
            .collect();
        inserts.sort_unstable();
        inserts.dedup();
        let end = accessible.end;
        let ends_in_newline = end > accessible.start
            && self
                .active
                .buffer
                .slice_to_string(self.active.buffer.prev_grapheme(end)..end)
                .ends_with('\n');
        // Pasting line-wise after the last line of a buffer (or narrowed
        // region) with no trailing newline: add the break before the text
        // instead. Track `prepended_nl` explicitly so pasting a real blank line
        // (`"\n"`) still selects it instead of collapsing to empty.
        let piece = |at: usize| -> (String, bool) {
            if linewise && after && at == end && end > accessible.start && !ends_in_newline {
                (
                    format!("\n{}", text.strip_suffix('\n').unwrap_or(&text)),
                    true,
                )
            } else {
                (text.clone(), false)
            }
        };
        let pieces: Vec<(usize, String, bool)> = inserts
            .iter()
            .map(|&at| {
                let (t, prepended_nl) = piece(at);
                (at, t, prepended_nl)
            })
            .collect();
        self.begin_undo_group();
        for (at, t, _) in pieces.iter().rev() {
            self.edit(*at..*at, t);
        }
        self.end_undo_group();
        // Select each pasted piece, shifting by the text inserted before it.
        let mut shift = 0;
        let mut sels = Vec::new();
        for (at, t, prepended_nl) in &pieces {
            let s = at + shift;
            let e = s + t.len();
            let s = if *prepended_nl { s + 1 } else { s };
            sels.push((s, e));
            shift += t.len();
        }
        self.set_selections(sels, cx);
    }

    /// The text inside a block rectangle: columns `[left, right]` of rows
    /// `[top, bottom]`, one buffer line per row joined by newlines (rows shorter
    /// than `left` contribute an empty string).
    fn block_text(&self, rect: BlockRect) -> String {
        self.block_row_spans(rect)
            .into_iter()
            .map(|span| self.active.buffer.slice_to_string(span))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn evil_disable(&mut self, cx: &mut Context<Self>) {
        // Same contract as `evil_enable`: drop the Helix flag too, or
        // `(helix-enabled?)` keeps reporting Helix with no modal mode on at all
        // (which is how `C-h t` ended up opening the Helix tutorial in Emacs
        // mode).
        self.leave_helix(cx);
        self.evil = EvilState::Disabled;
        cx.notify();
    }

    // --- evil paste (`p` / `P`) ------------------------------------------

    /// Vim `p` (after) / `P` (before). Pastes the most recent kill, choosing
    /// line-wise or character-wise placement from the flag set by the last
    /// yank/delete (`evil_yank_linewise`).
    pub(super) fn evil_paste(&mut self, after: bool, cx: &mut Context<Self>) {
        // `"ap` / `"+p` / `"0p`: paste a register instead of the kill ring.
        // Peeked, not taken, so `"a3p` pastes it three times; the register
        // prefix expires at the next command boundary.
        let reg = self
            .vim_active()
            .then_some(self.vim.pending_register)
            .flatten();
        if let Some(r) = reg {
            if r == '_' {
                return;
            }
            match self.evil_register_value(r, cx) {
                Some(v) if v.linewise => self.evil_paste_linewise(&v.text, after, cx),
                Some(v) => self.evil_paste_charwise(&v.text, after, cx),
                None => self.echo(format!("Register {r} is empty"), cx),
            }
            return;
        }
        // Reconcile with the system clipboard before pasting, so `p` pastes what
        // was last copied anywhere. External text carries no line-wise marker, so
        // paste it char-wise.
        if self.sync_clipboard_into_kill_ring(cx) {
            self.evil_yank_linewise = false;
        }
        let Some(text) = self.kill_ring.last().cloned() else {
            self.echo("Kill ring is empty", cx);
            return;
        };
        if self.evil_yank_linewise {
            self.evil_paste_linewise(&text, after, cx);
        } else {
            self.evil_paste_charwise(&text, after, cx);
        }
    }

    /// Character-wise paste: insert after (vim `p`) or before (`P`) the grapheme
    /// under the cursor, leaving the cursor on the last grapheme pasted.
    fn evil_paste_charwise(&mut self, text: &str, after: bool, cx: &mut Context<Self>) {
        let p = self.point();
        // After the char under the cursor — but never past the line end: on an
        // empty line `next_grapheme` would step over the break and paste onto
        // the NEXT line.
        let at = if after {
            let eol = self.active.buffer.line_range_at(p).end;
            self.active.buffer.next_grapheme(p).min(eol)
        } else {
            p
        };
        let end = self.edit(at..at, text);
        // Vim leaves the cursor on the last character of the inserted text.
        let cursor = if end > at {
            self.active.buffer.prev_grapheme(end)
        } else {
            end
        };
        self.collapse_to(cursor);
        cx.notify();
    }

    /// Line-wise paste: drop the killed line(s) on a fresh line below (vim `p`)
    /// or above (`P`) the current one, cursor at the first non-blank.
    fn evil_paste_linewise(&mut self, text: &str, after: bool, cx: &mut Context<Self>) {
        // A line yanked from the last line of a file with no trailing newline
        // has none; supply it so the paste still lands on a line of its own.
        let owned;
        let text = if text.ends_with('\n') {
            text
        } else {
            owned = format!("{text}\n");
            &owned
        };
        let line = self.active.buffer.line_range_at(self.point());
        let line_start = if after {
            if line.end < self.active.buffer.len() {
                // Insert at the start of the following line; `text` ends in '\n'.
                let at = self.active.buffer.next_grapheme(line.end);
                self.edit(at..at, text);
                at
            } else {
                // Last line (no trailing newline): add the break ourselves and
                // drop the trailing one from `text` so we don't leave a blank.
                let body = text.strip_suffix('\n').unwrap_or(text);
                let at = line.end;
                self.edit(at..at, &format!("\n{body}"));
                self.active.buffer.next_grapheme(at)
            }
        } else {
            let at = line.start;
            self.edit(at..at, text);
            at
        };
        self.collapse_to(self.first_non_blank(line_start));
        cx.notify();
    }

    /// The first non-whitespace byte on the line containing `offset` (or the
    /// line's end if it's all blank) — where vim parks the cursor after a
    /// line-wise paste or `^`.
    pub(super) fn first_non_blank(&self, offset: usize) -> usize {
        let line = self.active.buffer.line_range_at(offset);
        let text = self.active.buffer.slice_to_string(line.clone());
        match text.find(|c: char| !c.is_whitespace()) {
            Some(i) => line.start + i,
            None => line.start,
        }
    }

    // --- evil search (`/` `?` `n` `N`) and ex commands (`:`) --------------

    pub(super) fn evil_search_forward(&mut self, cx: &mut Context<Self>) {
        self.open_minibuffer("/", MinibufferPurpose::Search(Direction::Forward), "", cx);
    }

    pub(super) fn evil_search_backward(&mut self, cx: &mut Context<Self>) {
        self.open_minibuffer("?", MinibufferPurpose::Search(Direction::Backward), "", cx);
    }

    /// `n` — repeat the last search in its original direction (vim semantics:
    /// after `?`, `n` keeps going backward).
    pub(super) fn evil_search_next(&mut self, cx: &mut Context<Self>) {
        self.do_search(self.evil_search_forward, cx);
    }

    /// `N` — repeat the last search in the opposite direction.
    pub(super) fn evil_search_previous(&mut self, cx: &mut Context<Self>) {
        self.do_search(!self.evil_search_forward, cx);
    }

    /// Move point to the next/previous regex match of the stored query, wrapping
    /// around the buffer. The cursor lands on the start of the match.
    pub(super) fn do_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(query) = self.search_query.clone() else {
            return;
        };
        // Vim atoms (`\c`, `\<`) a `/` query may carry; plain regex passes through.
        let regex = match Regex::new(&super::ex::vim_pattern(&query, false)) {
            Ok(r) => r,
            Err(err) => {
                self.echo(format!("Invalid regex: {err}"), cx);
                return;
            }
        };
        let text = self.active.buffer.full_text();
        let point = self.point();
        // Narrowed: only matches wholly inside the accessible range count.
        let acc = self.accessible();
        let starts: Vec<usize> = regex
            .find_iter(&text)
            .filter(|m| acc.start <= m.start() && m.end() <= acc.end)
            .map(|m| m.start())
            .collect();
        if starts.is_empty() {
            self.echo(format!("No match for /{query}/"), cx);
            return;
        }
        let target = if forward {
            starts
                .iter()
                .find(|&&s| s > point)
                .copied()
                .unwrap_or(starts[0]) // wrap to first
        } else {
            starts
                .iter()
                .rev()
                .find(|&&s| s < point)
                .copied()
                .unwrap_or(*starts.last().unwrap()) // wrap to last
        };
        self.move_to(target, cx);
    }

    /// Vim's quit guard for app-wide non-`!` quit commands: when any buffer
    /// has unsaved changes, echo E37 (this buffer) or E162 (another one) and
    /// return `true` — the caller must not quit.
    pub(super) fn refuse_quit_if_modified(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(name) = self.modified_buffer_names().into_iter().next() else {
            return false;
        };
        if name == self.active.name {
            self.echo("E37: No write since last change (add ! to override)", cx);
        } else {
            self.echo(
                format!("E162: No write since last change for buffer \"{name}\""),
                cx,
            );
        }
        true
    }

    /// Vim's E37 guard for closing just the active buffer (`:q` while another
    /// real buffer remains open): only refuses when the active buffer itself
    /// has unsaved changes, leaving other buffers untouched.
    pub(super) fn refuse_quit_active_if_modified(&mut self, cx: &mut Context<Self>) -> bool {
        if self.active_has_unsaved_changes() {
            self.echo("E37: No write since last change (add ! to override)", cx);
            true
        } else {
            false
        }
    }
}
