//! Cursor/selection movement, core editing primitives, marks, and viewport scrolling for [`Editor`].

use std::ops::Range;

use gpui::{Context, px};

use highlights::highlight::Edit;

use super::*;

impl Editor {
    // --- Cursor / selection movement --------------------------------------

    /// Move point to `offset`, extending the region if the mark is active.
    pub(super) fn goto(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.active.mark_active {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
    }

    pub(super) fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_accessible(offset);
        self.active.selected_range = offset..offset;
        self.active.selection_reversed = false;
        self.reveal_point();
        self.ensure_cursor_visible();
        if let Some(message) = self.diagnostic_at_point() {
            self.status = message.into();
        }
        self.run_post_command_hook();
        cx.notify();
    }

    pub(super) fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_accessible(offset);
        if self.active.selection_reversed {
            self.active.selected_range.start = offset;
        } else {
            self.active.selected_range.end = offset;
        }
        if self.active.selected_range.end < self.active.selected_range.start {
            self.active.selection_reversed = !self.active.selection_reversed;
            self.active.selected_range =
                self.active.selected_range.end..self.active.selected_range.start;
        }
        self.ensure_cursor_visible();
        self.run_post_command_hook();
        cx.notify();
    }

    /// Fire `post-command-hook` when point's line changed since the last fire —
    /// the signal current-line decorations (e.g. inline blame) re-place on. The
    /// hook dispatches asynchronously (no reentrancy into cursor movement), and
    /// `run_hook` short-circuits when nothing is registered, so this is free
    /// unless a Scheme feature opts in.
    pub(super) fn run_post_command_hook(&mut self) {
        if !self.has_active_hook("post-command-hook") {
            return;
        }
        let line = self.active.buffer.line_index_at_byte(self.point());
        if self.last_hook_line == Some(line) {
            return;
        }
        self.last_hook_line = Some(line);
        self.run_hook("post-command-hook");
    }

    /// Target offset `delta` lines away, preserving the character column.
    /// Computed from the buffer so it works off-screen. Folded (invisible) lines
    /// are skipped, so moving over a collapsed section lands on the next visible
    /// line rather than inside the fold (where the cursor wouldn't be painted).
    pub(super) fn line_offset(&self, delta: isize) -> usize {
        let cursor = self.point();
        let line = self.active.buffer.line_index_at_byte(cursor);
        let target = if self.active.overlays.folds.is_empty() {
            let (first, last) = self
                .narrow_lines()
                .unwrap_or((0, self.active.buffer.line_count().saturating_sub(1)));
            (line as isize + delta).clamp(first as isize, last as isize) as usize
        } else {
            self.visible_line_offset(line, delta)
        };
        if target == line {
            return cursor;
        }
        let goal = self.active.buffer.char_column(cursor);
        self.active.buffer.byte_at_char_column(target, goal)
    }

    /// The line `delta` *visible* lines from `line`, skipping folded lines and
    /// clamping to the buffer. If there's no visible line that far in the given
    /// direction, returns the last reachable visible line (so the cursor stops
    /// at the section edge instead of vanishing into a fold).
    pub(super) fn visible_line_offset(&self, line: usize, delta: isize) -> usize {
        let last = self.active.buffer.line_count().saturating_sub(1) as isize;
        let step: isize = if delta >= 0 { 1 } else { -1 };
        let mut remaining = delta.unsigned_abs();
        let mut cur = line as isize;
        while remaining > 0 {
            let mut next = cur + step;
            while next >= 0 && next <= last && self.is_line_invisible(next as usize) {
                next += step;
            }
            if next < 0 || next > last {
                break; // no further visible line this way
            }
            cur = next;
            remaining -= 1;
        }
        cur as usize
    }

    /// Reveal (unfold) any fold hiding the line that now holds point, so a jump
    /// that lands inside a collapsed region — search, goto-line, xref, an LSP
    /// jump — makes the destination and the cursor visible. Vertical line motion
    /// skips folds instead of revealing them (see `line_offset`), so ordinary
    /// up/down navigation never triggers this. No-op when nothing is folded.
    pub(super) fn reveal_point(&mut self) {
        if self.active.overlays.folds.is_empty() {
            return;
        }
        let line = self.active.buffer.line_index_at_byte(self.point());
        if self.is_line_invisible(line) {
            self.active.overlays.folds.retain(|r| !r.contains(&line));
        }
    }

    /// The largest vertical scroll offset that still shows a full viewport of
    /// content: display rows (folds collapsed, inline-image/scale rows included)
    /// times the *painted* line height (`self.line_height`, not the unstyled
    /// `window.line_height()`), minus `viewport_h`, floored at 0. Every scroll
    /// clamp must go through this — clamping against the raw
    /// `buffer.line_count()` ignores folds and over-scrolls into blank space.
    pub(super) fn max_scroll_offset(&self, viewport_h: f32) -> f32 {
        (self.display_line_count() as f32 * f32::from(self.line_height) - viewport_h).max(0.0)
    }

    pub(super) fn ensure_cursor_visible(&mut self) {
        self.prose_note_activity();
        // Point moved (or a command asked to reveal it): let the post-paint
        // `reconcile_cursor_scroll` fine-tune against the exact shaped caret
        // position if the platform shaper differs from the wrap estimate.
        self.cursor_follow_pending = true;
        self.scroll_pinned_bottom = false;
        let lh = f32::from(self.line_height);
        let vh = f32::from(self.viewport_height);
        if lh <= 0.0 || vh <= 0.0 {
            return;
        }
        // Position in visual rows (folds collapsed, soft-wrapped rows counted).
        let point = self.point();
        let buffer_line = self.active.buffer.line_index_at_byte(point);
        let row =
            self.display_row_of_line(buffer_line) + self.cursor_wrap_sub_row(buffer_line, point);
        let top = row as f32 * lh;
        // A multi-line ghost suggestion reserves rows below point's line;
        // include them so showing one near the viewport bottom scrolls the
        // whole suggestion into view, not just its first line.
        let ghost_rows = match self.ghost_rows() {
            Some((g, rows)) if g == buffer_line => rows as f32,
            _ => 0.0,
        };
        let bottom = top + lh * (1.0 + ghost_rows);
        let max_margin = ((vh - lh) / 2.0).max(0.0);
        let margin = (self.scroll_margin as f32 * lh).min(max_margin);
        let mut scroll = f32::from(self.active.scroll_offset);
        if top < scroll + margin {
            scroll = (top - margin).max(0.0);
        } else if bottom > scroll + vh - margin {
            scroll = bottom + margin - vh;
        }
        let max = self.max_scroll_offset(vh);
        self.active.scroll_offset = px(scroll.clamp(0.0, max));
        self.ensure_cursor_visible_horizontal();
        self.multiplexer_client_sync_active_scroll();
    }

    /// Correct the vertical scroll against the cursor's *real* painted position.
    ///
    /// [`ensure_cursor_visible`] works from the visual-row wrap cache, which
    /// closely matches `shape_text`; after each paint `record_pane_wrap_measurements`
    /// has updated the cache with exact shaped row counts, and this nudges the
    /// scroll by any residual difference so the cursor always lands in view.
    pub fn reconcile_cursor_scroll(&mut self, cursor_top: Option<Pixels>, cx: &mut Context<Self>) {
        // Only follow the cursor on the frame after it moved. On a passive repaint
        // (mouse-wheel scroll, fontify, resize) the flag is clear, so a scroll away
        // from the cursor sticks instead of being yanked back to it.
        if !std::mem::take(&mut self.cursor_follow_pending) {
            return;
        }
        let Some(cursor_top) = cursor_top else {
            return;
        };
        let lh = f32::from(self.line_height);
        let vh = f32::from(self.viewport_height);
        if lh <= 0.0 || vh <= 0.0 {
            return;
        }
        let top = f32::from(cursor_top);
        let bottom = top + lh;
        let max_margin = ((vh - lh) / 2.0).max(0.0);
        let margin = (self.scroll_margin as f32 * lh).min(max_margin);
        let scroll = f32::from(self.active.scroll_offset);
        let target = if bottom > vh - margin {
            scroll + (bottom - (vh - margin))
        } else if top < margin {
            scroll + (top - margin)
        } else {
            scroll
        };
        let max = self.max_scroll_offset(vh);
        let target = target.clamp(0.0, max);
        if (target - scroll).abs() > 0.5 {
            self.active.scroll_offset = px(target);
            cx.notify();
        }
    }

    /// Keep the cursor within the visible columns when word-wrap is off, by
    /// scrolling horizontally. Uses display columns (expanding tabs to
    /// `tab_width` stops and accounting for wide glyphs) × `char_width`.
    /// With word-wrap on, the buffer never scrolls horizontally.
    pub(super) fn ensure_cursor_visible_horizontal(&mut self) {
        if self.word_wrap {
            self.h_scroll_offset = px(0.);
            return;
        }
        let cw = f32::from(self.char_width);
        let vw = f32::from(self.viewport_width);
        if cw <= 0.0 || vw <= 0.0 {
            return;
        }
        let line_start = self
            .active
            .buffer
            .line_range(self.active.buffer.line_index_at_byte(self.point()))
            .start;
        let prefix = self.active.buffer.slice_to_string(line_start..self.point());
        let cursor_x = crate::rect::display_width(&prefix, self.tab_width) as f32 * cw;
        let max_margin = (vw / 2.0 - cw).max(0.0);
        let margin = (self.hscroll_margin as f32 * cw).min(max_margin);
        let mut h = f32::from(self.h_scroll_offset);
        if cursor_x < h + margin {
            h = (cursor_x - margin).max(0.0);
        } else if cursor_x > h + vw - margin {
            h = cursor_x - vw + margin;
        }
        self.h_scroll_offset = px(h.max(0.0));
    }

    pub(super) fn offset_for_position(&self, position: Point<Pixels>) -> usize {
        let Some(bounds) = self.last_bounds else {
            return 0;
        };
        // The *real* line height from the last paint. NOT `window.line_height()`:
        // inside a mouse-event handler that returns the unstyled default, which
        // differs from the editor's font-driven height and would mis-compute the
        // wrapped-row index (`position.y / line_height`) — so a click on a soft-
        // wrapped line lands on the wrong visual row (cursor "jumps" elsewhere).
        let line_height = self.line_height;
        // Map a click to a byte offset within a (possibly wrapped) line. `top` is
        // the line's top relative to the element; `wrapped` knows how to resolve a
        // local (x, y) — including which visual row y falls on — to a byte index.
        let hit = |line: &LineLayout| {
            let local = point(
                position.x - bounds.left() + self.h_scroll_offset - line.indent,
                position.y - bounds.top() - line.top,
            );
            let idx = match line.wrapped.closest_index_for_position(local, line_height) {
                Ok(i) | Err(i) => i,
            };
            // `idx` is a display index; map it back past any hidden ranges.
            line.range.start
                + line
                    .from_display(idx)
                    .min(line.range.end - line.range.start)
        };
        for line in &self.lines {
            let bottom = bounds.top() + line.top + line.height;
            if position.y < bottom {
                return hit(line);
            }
        }
        self.lines.last().map_or(0, hit)
    }

    /// Byte offset at the start of the line a click at vertical position `y`
    /// falls on in the selected pane — computed straight from the pane's painted
    /// bounds and scroll, *not* `self.lines`. Unlike [`offset_for_position`], this
    /// stays correct on the very frame a pane's buffer is swapped in (which clears
    /// `self.lines`), so a click that also focuses a special pane lands on the
    /// right line. Column is the line start; special-buffer commands act per-line.
    pub(super) fn line_start_for_click_y(&self, y: Pixels, line_height: Pixels) -> Option<usize> {
        let top = self
            .pane_bounds
            .iter()
            .find(|(id, _)| *id == self.selected_pane)
            .map(|(_, b)| b.top())?;
        let rel = f32::from(y - top) + f32::from(self.active.scroll_offset);
        let row = (rel.max(0.0) / f32::from(line_height).max(1.0)) as usize;
        let line = self.buffer_line_at_visual_row(row);
        Some(self.active.buffer.line_range(line).start)
    }

    /// Index of the cached visible line containing `offset`, if it's on screen.
    pub(super) fn line_index_at(&self, offset: usize) -> Option<usize> {
        self.lines
            .iter()
            .position(|l| offset >= l.range.start && offset <= l.range.end)
    }

    // --- Editing primitives (all edits funnel through `edit` for undo) -----

    /// Shift the active buffer's decorations to track an edit that replaced
    /// `[start, old_end)` with `new_len` bytes (`line_delta` net newlines, the
    /// edit beginning on `start_line`): its [`Overlays`] (see
    /// [`Overlays::adjust_for_edit`]) plus the line-keyed gutter dots and
    /// inline images, which otherwise stay on stale line numbers — a
    /// breakpoint dot or an Org inline image would sit beside the wrong line
    /// after a line is added above it, and nothing repaints them on edit.
    pub(super) fn adjust_overlays(
        &mut self,
        start: usize,
        old_end: usize,
        new_len: usize,
        line_delta: isize,
        start_line: usize,
    ) {
        // Newlines inserted at column 0 push `start_line`'s own text down, so
        // its line decorations go with it — else Enter at the start of a
        // heading leaves the heading's scale/chevron on the now-empty line
        // above.
        let carry = line_delta != 0
            && old_end == start
            && self.active.buffer.line_range(start_line).start == start;
        let doc = &mut self.active;
        doc.overlays
            .adjust_for_edit(start, old_end, new_len, line_delta, start_line, carry);
        shift_line_map(&mut doc.gutter_dots, start_line, line_delta, carry);
        shift_line_map(&mut doc.line_images, start_line, line_delta, carry);
    }

    /// Whether replacing bytes `[a, b)` would touch a `read-only` text property
    /// range `[s, e)`: it may not overlap it, insert strictly inside or at its
    /// start (`s <= a < e`), or delete the char just before it (`b == s`, the
    /// newline that holds a protected line prefix in place). Inserting at `e`
    /// — right after a protected prefix — is allowed. All three cases reduce
    /// to `a < e && b >= s`.
    pub(super) fn edit_hits_read_only(&self, a: usize, b: usize) -> bool {
        self.active
            .overlays
            .props
            .iter()
            .any(|(r, k, _)| k == "read-only" && a < r.end && b >= r.start)
    }

    /// Apply a buffer edit and record its inverse for undo. Returns the byte
    /// offset just past the inserted text. Highlighting is updated
    /// **incrementally**: the edit's positions are captured before the change,
    /// then tree-sitter reuses the unchanged subtrees on reparse.
    pub(super) fn edit(&mut self, range: Range<usize>, new_text: &str) -> usize {
        // `read-only` text properties (occur-edit / wgrep's `file:line:`
        // prefixes) refuse any edit touching them; point stays put.
        if self.edit_hits_read_only(range.start, range.end) {
            self.status = "Text is read-only".into();
            return self.point();
        }
        // `read-only-mode` refuses every change.
        if self.active.read_only {
            self.status = format!("Buffer is read-only: {}", self.active.name).into();
            return self.point();
        }
        // A ghost suggestion never survives a buffer change — the text it was
        // computed against is gone. Eager clearing here (every mutation funnels
        // through `edit`) is what keeps the ghost free of any byte bookkeeping.
        self.active.ghost = None;
        // Normalize once, up front, so the undo record, the highlighter's
        // InputEdit, LSP sync, and overlay shifts all agree with what the rope
        // actually does (it repairs bad ranges itself — see `Buffer::replace`).
        let range = self.active.buffer.clamp_range(range);
        // Narrowed: nothing outside the accessible range may change (see
        // `narrow_edit`); a whole-buffer rewrite is cut to its real change.
        let full_len = new_text.len();
        let narrowed = match self.narrow_edit(range, new_text) {
            Ok(edit) => edit,
            Err(msg) => {
                self.status = msg.into();
                return self.point();
            }
        };
        let range = narrowed.range;
        // What a trimmed edit left off the end of `new_text`, for the return.
        let trimmed_tail = full_len - narrowed.text.end;
        let new_text = &new_text[narrowed.text];
        let range_start = range.start;
        self.record_undo(UndoRecord {
            at: range.start,
            removed: self.active.buffer.slice_to_string(range.clone()),
            inserted: new_text.to_string(),
        });

        // Capture pre-edit byte/point positions while the old text still exists.
        let positions = self.active.highlighter.is_some().then(|| {
            (
                range.start,
                range.end,
                self.active.buffer.point_at(range.start),
                self.active.buffer.point_at(range.end),
            )
        });

        let cursor = self.apply_tracked_replace(range, new_text);
        if narrowed.bounds.is_some() {
            self.active.narrow = narrowed.bounds;
        }
        self.active.modified = true;
        if let Some((start_byte, old_end_byte, start_point, old_end_point)) = positions {
            let new_end_byte = start_byte + new_text.len();
            let new_end_point = self.active.buffer.point_at(new_end_byte);
            let highlighter = self.active.highlighter.as_mut().unwrap();
            highlighter.apply_edit(&Edit {
                start_byte,
                old_end_byte,
                new_end_byte,
                start_point,
                old_end_point,
                new_end_point,
            });
            highlighter.reparse(self.active.buffer.rope());
            self.multiplexer_host_broadcast_highlights(self.active.id);
        }
        // The change marks `[ ] .`.
        self.set_auto_mark('[', range_start);
        // `]` sits ON the last inserted char — its start byte, never mid-codepoint
        // (`len - 1` would land inside a multibyte char like `é`).
        let last_char = new_text.char_indices().next_back().map_or(0, |(i, _)| i);
        self.set_auto_mark(']', range_start + last_char);
        self.set_auto_mark('.', range_start);
        // Emacs `after-change-functions`. Guarded, so it costs nothing unless a
        // hook is registered (then it opts into a dispatch per edit).
        self.run_hook("after-change-functions");
        cursor + trimmed_tail
    }

    /// Replace the (already normalized) byte `range` with `new_text` and keep
    /// everything that tracks buffer positions in step — LSP incremental sync,
    /// Scheme markers, Vim marks / jump list, and byte-range overlays — but
    /// record nothing for undo. Shared by [`Self::edit`] and undo/redo replay
    /// (an undo is an ordinary document change as far as all of these are
    /// concerned). Returns the byte offset just past the inserted text.
    pub(super) fn apply_tracked_replace(&mut self, range: Range<usize>, new_text: &str) -> usize {
        let (start, old_end) = (range.start, range.end);
        // Capture pre-change LSP positions BEFORE mutating the rope: skipping
        // this leaves an incremental-sync server (rust-analyzer, gopls, …)
        // permanently out of step with the buffer.
        let lsp_change = self.lsp_change_positions(start, old_end);
        // Line breaks removed (the editor's lines are `\n`-only, so this is a
        // line-index difference — no slice needed).
        let removed_newlines = self.active.buffer.line_index_at_byte(old_end)
            - self.active.buffer.line_index_at_byte(start);
        let multiplexer_removed = self
            .multiplexer_host
            .is_some()
            .then(|| self.active.buffer.slice_to_string(range.clone()));
        let cursor = self.active.buffer.replace(range, new_text);
        let active_id = self.active.id;
        if let Some(removed) = multiplexer_removed {
            self.multiplexer_host_on_text_edit(active_id, start, old_end, &removed, new_text);
        }
        if self.active.remote.is_some() {
            self.multiplexer_client_on_local_text_edit(active_id, start, old_end, new_text);
        }
        if let Some(change) = lsp_change {
            self.lsp_did_change(change, new_text);
        }
        // Move any markers tracking positions in this buffer, and the Vim
        // marks / jump list.
        self.script.adjust_markers(start, old_end, new_text.len());
        self.shift_narrow(start, old_end, new_text.len());
        if let Some(input) = self.active.repl_input {
            self.active.repl_input = Some(anvil_repl::shift_repl_input(
                input,
                start,
                old_end,
                new_text.len(),
            ));
        }
        self.shift_vim_positions(start, old_end, new_text.len());
        self.emacs_shift_positions(start, old_end, new_text.len());
        // Shift byte-range overlays the same way so they stay aligned until the
        // debounced re-fontify runs — otherwise hidden ranges / faces below the
        // edit point at stale bytes for a frame and visibly flicker (e.g. an Org
        // heading's hidden stars momentarily reappear and its indent jumps), and
        // after an undo (with no after-change hook fired) nothing repaints them.
        let line_delta = new_text.matches('\n').count() as isize - removed_newlines as isize;
        let start_line = self.active.buffer.byte_to_position(start).0;
        self.adjust_overlays(start, old_end, new_text.len(), line_delta, start_line);
        cursor
    }

    /// Reparse the whole buffer from scratch. Used on initial load and after
    /// undo, where edit deltas aren't tracked.
    pub(super) fn parse_full(&mut self) {
        if let Some(highlighter) = self.active.highlighter.as_mut() {
            highlighter.set_text(self.active.buffer.rope());
            self.multiplexer_host_broadcast_highlights(self.active.id);
        }
    }

    /// Replace the active buffer's entire text with `new` (one undoable edit),
    /// reparse, and put point at `point` clamped to the new length. The shared
    /// "revert / reformat in place, preserving point" primitive used by
    /// revert-buffer, auto-revert, LSP formatting, workspace edits, and
    /// completion accepts.
    pub(super) fn replace_whole_buffer(&mut self, new: &str, point: usize, cx: &mut Context<Self>) {
        let len = self.active.buffer.len();
        self.edit(0..len, new);
        self.parse_full();
        // Clamp AND floor to a char boundary: the old point can land inside a
        // multibyte char of the new text.
        let point = self.active.buffer.snap(point);
        self.move_to(point, cx);
    }

    /// Replace the active buffer's entire text even when it is read-only or
    /// narrowed (used by disk reverts so `note_synced` never records new on-disk
    /// bytes against stale buffer content). Restores the `read_only` flag.
    pub(super) fn replace_whole_buffer_force(
        &mut self,
        new: &str,
        point: usize,
        cx: &mut Context<Self>,
    ) {
        let was_read_only = self.active.read_only;
        let saved_props = std::mem::take(&mut self.active.overlays.props);
        let saved_narrow = self.active.narrow.take();
        self.active.read_only = false;
        self.replace_whole_buffer(new, point, cx);
        self.active.read_only = was_read_only;
        // Re-clamp any surviving narrowing to the reverted buffer; drop if it
        // collapsed or spans the whole buffer.
        if let Some(n) = saved_narrow {
            let s = self.active.buffer.snap(n.start);
            let e = self.active.buffer.snap(n.end).max(s);
            if e > s && (s > 0 || e < self.active.buffer.len()) {
                self.active.narrow = Some(s..e);
                let clamped = self.clamp_accessible(self.point());
                self.collapse_to(clamped);
            }
        }
        // Preserve non-read-only properties clamped to the new buffer; drop
        // stale read-only spans that belonged to the previous text.
        let len = self.active.buffer.len();
        self.active.overlays.props = saved_props
            .into_iter()
            .filter_map(|(r, k, v)| {
                let s = self.active.buffer.snap(r.start.min(len));
                let e = self.active.buffer.snap(r.end.min(len)).max(s);
                (e > s).then_some((s..e, k, v))
            })
            .collect();
    }

    /// Insert `text`, replacing the active region if any.
    pub(super) fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let cursor = self.edit(self.active.selected_range.clone(), text);
        self.collapse_to(cursor);
        // Follow the cursor: plain self-insert, newlines, and tab-indent all route
        // through here, so without this the viewport won't scroll when typing past
        // the bottom of the view (the other edit helpers already do this).
        self.ensure_cursor_visible();
        cx.notify();
    }

    /// electric-pair-mode handling for a single typed delimiter `ch` over
    /// `range`. Returns true if it fully handled the insertion (so the caller
    /// should not also self-insert): wraps an active region, types over an
    /// auto-inserted closer, or inserts an opener's partner and sits between.
    pub(super) fn electric_pair_insert(
        &mut self,
        range: &Range<usize>,
        ch: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let c = ch.chars().next().unwrap();
        // In Lisp, `'` and `` ` `` are quote prefixes, never paired delimiters:
        // `'(` must not become `'()'`.
        if matches!(c, '\'' | '`') && self.is_lisp_buffer() {
            return false;
        }
        // Active region: wrap it in the delimiter pair.
        if !range.is_empty() {
            let Some(close) = open_delim_partner(c) else {
                return false;
            };
            let inner = self.active.buffer.slice_to_string(range.clone());
            let cursor = self.edit(range.clone(), &format!("{ch}{inner}{close}"));
            self.collapse_to(cursor);
            self.ensure_cursor_visible();
            cx.notify();
            return true;
        }
        let at = range.start;
        // Type over an auto-inserted closer rather than doubling it.
        if is_close_delim(c) {
            let nxt = self.active.buffer.next_grapheme(at);
            if self.active.buffer.slice_to_string(at..nxt) == ch {
                self.collapse_to(nxt);
                self.ensure_cursor_visible();
                cx.notify();
                return true;
            }
        }
        // After an opener, insert its partner and place point between the two —
        // but not right before a word char (e.g. an apostrophe in "don't").
        if let Some(close) = open_delim_partner(c) {
            let nxt = self.active.buffer.next_grapheme(at);
            let next_is_word = self
                .active
                .buffer
                .slice_to_string(at..nxt)
                .chars()
                .next()
                .is_some_and(|n| n.is_alphanumeric() || n == '_');
            if !next_is_word {
                let before = self.active.buffer.len();
                let cursor = self.edit(at..at, &format!("{ch}{close}"));
                // A refused edit (read-only text) returns point unchanged — only
                // step back between the pair when it was actually inserted.
                if self.active.buffer.len() != before {
                    self.collapse_to(cursor - close.len());
                }
                self.ensure_cursor_visible();
                cx.notify();
                return true;
            }
        }
        false
    }

    /// Delete `range`, collapsing point to its start.
    pub(super) fn delete_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if range.is_empty() {
            return;
        }
        let cursor = self.edit(range, "");
        self.collapse_to(cursor);
        // Follow the cursor: backspace/delete/delete-word/kill all route through
        // here, so without this the viewport won't scroll to the new point — e.g.
        // backspacing the last (off-screen) line deletes it but the view stays put,
        // so it looks like nothing happened.
        self.ensure_cursor_visible();
        cx.notify();
    }

    /// Like `delete_range` but saves the deleted text to the kill ring.
    pub(super) fn kill_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if range.is_empty() {
            return;
        }
        if self.refuse_read_only(cx) {
            return;
        }
        // Vim `"_d`: the black hole register swallows the text.
        let reg = self.take_kill_register();
        if reg != Some('_') {
            // C-k/C-w/M-d also feed the OS clipboard.
            let killed = self.active.buffer.slice_to_string(range.clone());
            self.file_kill(registers::KillKind::Delete, reg, killed, false, cx);
        } else {
            self.vim.registers.clear_last_written();
        }
        self.delete_range(range, cx);
    }

    pub(super) fn collapse_to(&mut self, offset: usize) {
        self.active.selected_range = offset..offset;
        self.active.selection_reversed = false;
        self.active.marked_range = None;
        self.active.mark_active = false;
        self.rect_mark = false;
    }

    pub(super) fn region(&self) -> Option<Range<usize>> {
        let r = self.visual_region();
        (!r.is_empty()).then_some(r)
    }

    /// The byte range an operation acts on and the renderer highlights. In evil
    /// Visual state this is *inclusive* of the grapheme under the block cursor
    /// (vim semantics), so the emacs-exclusive `selected_range` is extended one
    /// grapheme to the right. With the cursor ON the line end (after `$`, or on
    /// an empty line) that grapheme is the line break, as in Vim: `v$d` joins
    /// the lines and `vd` on an empty line deletes it. Normal state never rests
    /// there (see `evil_clamp_cursor`), so a plain `vd` can't join by accident.
    pub(super) fn visual_region(&self) -> Range<usize> {
        let r = self.active.selected_range.clone();
        match self.evil {
            EvilState::Visual => {
                let end = self
                    .active
                    .buffer
                    .next_grapheme(r.end)
                    .min(self.active.buffer.len());
                r.start..end.max(r.start)
            }
            // Line-wise Visual (`V`): round the raw selection out to whole lines —
            // from the start of the first line through the start of the line
            // *after* the last, so the trailing newline is included and a
            // line-wise `d`/`y` takes the whole line. At EOF (no trailing
            // newline) stop at the buffer end.
            EvilState::VisualLine => {
                let (lo, hi) = (r.start.min(r.end), r.start.max(r.end));
                let start = self.active.buffer.line_range_at(lo).start;
                let last = self.active.buffer.line_range_at(hi);
                let end = if last.end < self.active.buffer.len() {
                    self.active.buffer.next_grapheme(last.end)
                } else {
                    last.end
                };
                start..end
            }
            _ => r,
        }
    }

    /// The rectangle of a block-wise Visual selection (`C-v`) as
    /// `(top_row, bottom_row, left_col, right_col)` in 0-based line indices and
    /// character columns — the bounding box of the two corners
    /// `selected_range.start`/`.end`. `None` unless in [`EvilState::VisualBlock`].
    /// `right_col` is the cursor's own column (inclusive, vim semantics).
    pub(super) fn visual_block_rect(&self) -> Option<(usize, usize, usize, usize)> {
        if !matches!(self.evil, EvilState::VisualBlock) {
            return None;
        }
        let row_col = |off: usize| -> (usize, usize) {
            let row = self.active.buffer.line_index_at_byte(off);
            let line_start = self.active.buffer.line_range(row).start;
            let col =
                self.active.buffer.byte_to_char(off) - self.active.buffer.byte_to_char(line_start);
            (row, col)
        };
        let (ra, ca) = row_col(self.active.selected_range.start);
        let (rb, cb) = row_col(self.active.selected_range.end);
        Some((ra.min(rb), ra.max(rb), ca.min(cb), ca.max(cb)))
    }

    /// Block-selection rectangle for pane `id`, for the renderer (selected pane
    /// only; `None` otherwise or when neither block-wise Visual nor
    /// `rectangle-mark-mode` is on).
    pub fn pane_visual_block(&self, id: usize) -> Option<BlockSel> {
        if id != self.selected_pane {
            return None;
        }
        if let Some((top, bottom, mark, point)) = self.rect_mark_corners() {
            return Some(BlockSel::Display {
                top,
                bottom,
                corners: (mark, point),
            });
        }
        let (top, bottom, left, right) = self.visual_block_rect()?;
        Some(BlockSel::Chars {
            top,
            bottom,
            left,
            right,
        })
    }

    // --- Command implementations ------------------------------------------

    pub(super) fn delete_char_forward(&mut self, cx: &mut Context<Self>) {
        let range = self.region().unwrap_or_else(|| {
            let p = self.point();
            p..self.active.buffer.next_grapheme(p)
        });
        self.delete_range(range, cx);
    }

    /// Vim `r<char>`: overwrite the single grapheme under the cursor with `ch`,
    /// then keep the cursor on the replaced character (Normal mode unchanged).
    /// A no-op — vim's "beep" — when point sits on the line break or past the
    /// end of the buffer, since there is no character there to replace.
    pub(super) fn evil_replace_char(&mut self, ch: &str, cx: &mut Context<Self>) {
        let p = self.point();
        let line = self.active.buffer.line_range_at(p);
        if p >= line.end {
            return;
        }
        // `3rx` overwrites 3 chars — but, like vim, nothing when the line has
        // fewer than that many left.
        let n = std::mem::replace(&mut self.evil_replace_count, 1).max(1);
        let mut end = p;
        for _ in 0..n {
            if end >= line.end {
                return;
            }
            end = self.active.buffer.next_grapheme(end);
        }
        let graphemes = self
            .active
            .buffer
            .slice_to_string(p..end)
            .graphemes(true)
            .count();
        self.replace_region(p, end, &ch.repeat(graphemes), cx);
        // Vim leaves the cursor on the last replaced char.
        let last = self.active.buffer.prev_grapheme(p + ch.len() * graphemes);
        self.move_to(last.max(p), cx);
    }

    pub(super) fn delete_char_backward(&mut self, cx: &mut Context<Self>) {
        if self.has_extra_cursors() && self.region().is_none() {
            self.multi_delete_back(cx);
            return;
        }
        let range = self.region().unwrap_or_else(|| {
            let p = self.point();
            self.active.buffer.prev_grapheme(p)..p
        });
        self.delete_range(range, cx);
    }

    pub(super) fn set_mark(&mut self, cx: &mut Context<Self>) {
        let p = self.point();
        self.active.selected_range = p..p;
        self.active.selection_reversed = false;
        self.active.mark_active = true;
        self.rect_mark = false;
        self.echo("Mark set", cx);
    }

    pub(super) fn exchange_point_and_mark(&mut self, cx: &mut Context<Self>) {
        if self.active.selected_range.is_empty() {
            self.echo("No mark set", cx);
            return;
        }
        self.active.selection_reversed = !self.active.selection_reversed;
        self.active.mark_active = true;
        self.ensure_cursor_visible();
        cx.notify();
    }

    pub(super) fn mark_whole_buffer(&mut self, cx: &mut Context<Self>) {
        self.active.selected_range = self.accessible();
        self.active.selection_reversed = false;
        self.active.mark_active = true;
        self.ensure_cursor_visible();
        cx.notify();
    }

    // The explicitly-addressed primitives below take offsets straight from
    // Scheme, so they normalize (swap inverted ends, clamp, floor to a char
    // boundary) rather than trust them — Emacs accepts `(delete-region 9 3)`.
    pub(super) fn delete_region(&mut self, start: usize, end: usize, cx: &mut Context<Self>) {
        let range = self.active.buffer.clamp_range(start..end);
        if !range.is_empty() {
            let cursor = self.edit(range, "");
            self.collapse_to(cursor);
            cx.notify();
        }
    }

    pub(super) fn replace_region(
        &mut self,
        start: usize,
        end: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let range = self.active.buffer.clamp_range(start..end);
        let cursor = self.edit(range, text);
        self.collapse_to(cursor);
        cx.notify();
    }

    pub(super) fn insert_at(&mut self, pos: usize, text: &str, cx: &mut Context<Self>) {
        let pos = self.active.buffer.snap(pos);
        let cursor = self.edit(pos..pos, text);
        self.collapse_to(cursor);
        cx.notify();
    }

    pub(super) fn scroll_page(&mut self, dir: isize, cx: &mut Context<Self>) {
        let lh = f32::from(self.line_height);
        let page = if lh <= 0.0 {
            1
        } else {
            ((f32::from(self.viewport_height) / lh).floor() as isize - 2).max(1)
        };
        self.move_to(self.line_offset(dir * page), cx);
    }

    /// Scroll half a page (evil `C-d` / `C-u`): `dir` +1 down, -1 up.
    pub(super) fn scroll_half(&mut self, dir: isize, cx: &mut Context<Self>) {
        let lh = f32::from(self.line_height);
        let half = if lh <= 0.0 {
            1
        } else {
            ((f32::from(self.viewport_height) / lh).floor() as isize / 2).max(1)
        };
        // `goto` extends an active selection, so Visual `C-d`/`C-u` grow it.
        self.goto(self.line_offset(dir * half), cx);
    }

    /// `C-l` — Emacs `recenter-top-bottom`. Successive presses cycle the line at
    /// point through the middle, top, then bottom of the window; the cycle resets
    /// whenever point has moved since the last press. (On a buffer that already
    /// fits the window there's nothing to scroll, just as in Emacs.)
    pub(super) fn recenter(&mut self, cx: &mut Context<Self>) {
        let lh = f32::from(self.line_height);
        let vh = f32::from(self.viewport_height);
        if lh <= 0.0 || vh <= 0.0 {
            return;
        }
        let point = self.point();
        if point == self.recenter_point {
            self.recenter_cycle = (self.recenter_cycle + 1) % 3;
        } else {
            self.recenter_cycle = 0;
        }
        self.recenter_point = point;

        // Scroll space is visual rows (folds collapsed, image/scaled/wrapped
        // rows counted), as in `ensure_cursor_visible`.
        let buffer_line = self.active.buffer.line_index_at_byte(point);
        let row =
            self.display_row_of_line(buffer_line) + self.cursor_wrap_sub_row(buffer_line, point);
        let top = row as f32 * lh; // point's visual row flush with the window top
        let desired = match self.recenter_cycle {
            0 => top - vh / 2.0 + lh / 2.0, // middle
            1 => top,                       // top
            _ => top - vh + lh,             // bottom
        };
        let max = self.max_scroll_offset(vh);
        self.active.scroll_offset = px(desired.clamp(0.0, max));
        self.multiplexer_client_sync_active_scroll();
        cx.notify();
    }
}
