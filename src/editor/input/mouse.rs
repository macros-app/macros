//! Mouse down/move/up/scroll and selection handling for [`Editor`].

use std::time::Duration;

use gpui::{
    Bounds, Context, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta,
    ScrollWheelEvent, TouchPhase, Window, px,
};

use super::super::*;

impl Editor {
    // --- Mouse ------------------------------------------------------------

    pub(in crate::editor) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A click inside the completion popup picks that candidate (rather than
        // dismissing the popup and moving the cursor).
        if let Some(hit) = self.completion_popup_hit
            && hit.bounds.contains(&event.position)
        {
            let row = ((event.position.y - hit.bounds.origin.y) / hit.row_height) as usize;
            if row < hit.rows {
                self.completion_click(hit.start + row, cx);
                return;
            }
        }
        self.completion_popup = None;
        self.completion_popup_hit = None;
        self.context_menu = None;
        // A click on a gutter fold chevron toggles that line's fold. Policy lives
        // in Scheme: we just route the line to `fold-toggle-at-line`. Checked
        // before cursor positioning so the click doesn't also move point.
        if let Some(line) = self
            .fold_hitboxes
            .iter()
            .find(|h| h.bounds.contains(&event.position))
            .map(|h| h.line)
        {
            self.run_script(&format!("(fold-toggle-at-line {line})"), cx);
            return;
        }
        // A click in a grid pane: cell / header / border / formula bar.
        if self.grid_mouse_down(
            event.position,
            event.button,
            event.click_count,
            event.modifiers.shift,
            cx,
        ) {
            return;
        }
        // A click in a hex pane: put point on that byte, start a selection.
        if self.hex_mouse_down(event.position, event.button, event.modifiers.shift, cx) {
            return;
        }
        // A click in a prose pane: outline/frontmatter/margin/footer or prose text.
        if self.prose_mouse_down(
            event.position,
            event.button,
            event.click_count,
            event.modifiers.shift,
            cx,
        ) {
            return;
        }
        // A click in a terminal pane: Cmd/Ctrl-click opens hyperlinks/URLs/files;
        // when the running app enabled mouse tracking (and Shift isn't held to
        // force selection), forward the pointer event to the PTY; otherwise
        // start a grid text selection (and focus it).
        let link_mod = if cfg!(target_os = "macos") {
            event.modifiers.platform
        } else {
            event.modifiers.control
        };
        if link_mod && self.terminal_link_click(event.position, cx) {
            return;
        }
        if self.terminal_mouse_down(event.position, event.button, &event.modifiers, cx) {
            return;
        }
        if self.terminal_selection_begin(event.position, cx) {
            return;
        }
        // A click in another pane focuses it (Emacs: mouse selects the window);
        // for a normal buffer the cursor is positioned by a *subsequent* click.
        // Special buffers (dired-sidebar/dired/…) act on the first click, so fall
        // through to position the cursor and run their `mouse-1` binding below.
        // A plain click drops any Visual selection back to Normal, as in Vim.
        // Done before the pane-switch return below: the evil state is shared
        // across panes, so leaving it Visual would make the next `d` act on
        // whatever the newly focused pane has selected.
        if !event.modifiers.shift
            && matches!(
                self.evil,
                EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
            )
        {
            self.evil = EvilState::Normal;
        }
        if let Some(pane) = self.pane_at_position(event.position)
            && pane != self.selected_pane
        {
            self.select_pane(pane, cx);
            if self.active.special.is_none() {
                return;
            }
        }
        self.active.mark_active = false;
        self.special_click = None;
        self.special_select_drop();
        // In a special (read-only) buffer, a plain left press positions the
        // cursor on the clicked line and starts a drag selection, as in Emacs.
        // When the mode binds `mouse-1` (dired-sidebar-visit, etc.), the
        // binding runs on the release if the pointer stayed put (a click); a
        // press that moves is a drag and selects text instead (see
        // `SpecialClick`). The line is mapped from pane geometry rather than
        // `self.lines`, so a click that *also* focuses the pane (cursor was in
        // another buffer) still lands on the right line this frame instead of
        // needing a second click.
        if self.active.special.is_some() && !event.modifiers.shift {
            // Normally map the click through the painted line layout (handles
            // wrapped lines exactly). On the frame a click *also* focuses this
            // pane, `self.lines` was just cleared and isn't repainted yet, so fall
            // back to mapping straight from pane geometry.
            let offset = if self.lines.is_empty() {
                // `self.line_height` is the real height from the last paint;
                // `window.line_height()` in an event handler is the unstyled
                // default and would scale every row off (clicks land one line up).
                self.line_start_for_click_y(event.position.y, self.line_height)
            } else {
                Some(self.offset_for_position(event.position))
            };
            if let Some(offset) = offset {
                self.move_to(offset, cx);
            }
            match self
                .keymap
                .resolve(&self.active.modes, "mouse-1")
                .map(str::to_string)
            {
                // The binding waits for the release; until then the press may
                // still turn into a drag.
                Some(expr) => {
                    self.special_click = Some(SpecialClick {
                        origin: event.position,
                        expr,
                    });
                }
                None => {
                    if let Some(offset) = offset
                        && event.click_count >= 2
                    {
                        self.select_by_click(offset, event.click_count >= 3, cx);
                        return;
                    }
                }
            }
            self.is_selecting = true;
            return;
        }
        let offset = self.offset_for_position(event.position);
        if !event.modifiers.shift && event.click_count >= 2 {
            // Double-click selects the word, triple-click the line. No drag
            // after these: pointer jitter would otherwise shrink the selection.
            self.select_by_click(offset, event.click_count >= 3, cx);
            return;
        }
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(offset, cx);
            self.evil_sync_mouse_selection();
        } else {
            // Helix: a click replaces ALL selections with one cursor.
            if self.modal_helix && self.has_extra_cursors() {
                self.mc_clear(cx);
            }
            self.move_to(offset, cx);
            self.evil_clamp_cursor();
        }
    }

    /// Right-click: open the floating context menu at the pointer position,
    /// offering spelling/grammar suggestions, LSP quick fixes, navigation, and
    /// standard edit actions.
    pub fn on_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.completion_popup = None;
        self.completion_popup_hit = None;
        self.titlebar_dropdown_close(cx);
        self.context_menu = None;

        if self.terminal_mouse_down(event.position, event.button, &event.modifiers, cx) {
            return;
        }

        if let Some(pane) = self.pane_at_position(event.position) {
            if self.pane_grid(pane).is_some() || self.pane_hex(pane).is_some() {
                return;
            }
            if pane != self.selected_pane {
                self.select_pane(pane, cx);
                self.open_context_menu(event.position, None, cx);
                return;
            }
        }
        if self.pane_terminal_id(self.selected_pane).is_some() {
            self.open_context_menu(event.position, None, cx);
            return;
        }
        let offset = if self.is_prose() {
            self.prose_offset_at(self.selected_pane, event.position)
        } else if self.lines.is_empty() {
            None
        } else {
            Some(self.offset_for_position(event.position))
        };
        if let Some(off) = offset {
            let inside_selection = self.region().is_some_and(|r| r.contains(&off));
            if !inside_selection {
                if matches!(
                    self.evil,
                    EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
                ) {
                    self.evil = EvilState::Normal;
                }
                self.active.mark_active = false;
                if self.modal_helix && self.has_extra_cursors() {
                    self.mc_clear(cx);
                }
                self.move_to(off, cx);
                self.evil_clamp_cursor();
            }
        }
        self.open_context_menu(event.position, offset, cx);
    }

    /// Double-click (`line` false) / triple-click (`line` true) selection. In
    /// evil Normal this enters Visual / Visual Line like Vim; elsewhere it's a
    /// plain (exclusive) selection of the word or the whole line + newline.
    fn select_by_click(&mut self, offset: usize, line: bool, cx: &mut Context<Self>) {
        // Not in a special buffer: see `evil_sync_mouse_selection`.
        let evil_visual = !self.modal_helix
            && matches!(self.evil, EvilState::Normal)
            && self.active.special.is_none();
        if self.modal_helix && self.has_extra_cursors() {
            self.mc_clear(cx);
        }
        let buf = &self.active.buffer;
        let range = if line {
            let lr = buf.line_range_at(offset);
            if evil_visual {
                // Visual Line rounds out to whole lines itself.
                lr.start..lr.start
            } else if lr.end < buf.len() {
                lr.start..buf.next_grapheme(lr.end)
            } else {
                lr
            }
        } else {
            let wr = buf.word_range_at(offset);
            if wr.is_empty() {
                // Past the end of the line: nothing to select, just a click.
                self.move_to(offset, cx);
                return;
            }
            if evil_visual {
                // Visual is inclusive of the char under the cursor: park the
                // cursor ON the word's last char, not past it.
                wr.start..buf.prev_grapheme(wr.end).max(wr.start)
            } else {
                wr
            }
        };
        self.move_to(range.start, cx);
        self.select_to(range.end, cx);
        if evil_visual {
            self.evil = if line {
                EvilState::VisualLine
            } else {
                EvilState::Visual
            };
        }
        // Visual needs the mark active; so do Helix verbs (`all_selections`).
        if evil_visual || self.modal_helix || self.active.special.is_some() {
            self.active.mark_active = true;
        }
        cx.notify();
    }

    /// Vim (`mouse=a`): a mouse-made selection in Normal state enters charwise
    /// Visual, so `d`/`y`/`c`/… act on the highlighted text instead of starting
    /// a Normal-state operator (`dd` would otherwise delete the cursor's line).
    /// Helix keeps selections in Normal, so it's left alone there.
    pub(in crate::editor) fn evil_sync_mouse_selection(&mut self) {
        if !matches!(self.evil, EvilState::Normal) || self.active.selected_range.is_empty() {
            return;
        }
        // Special buffers bypass the modal layers (their own keymap gets every
        // key), so Visual would do nothing there and, being shared across
        // panes, would follow the user into the next buffer. Keep a plain
        // region the copy commands can read.
        if self.active.special.is_some() {
            self.active.mark_active = true;
            return;
        }
        // Helix has no Visual state, but its verbs only see a selection whose
        // mark is active (`all_selections`), so a drag must activate it.
        if !self.modal_helix {
            self.evil = EvilState::Visual;
            self.dot_unrepeatable();
        }
        self.active.mark_active = true;
    }

    pub(in crate::editor) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Dragging a pane's buffer title pill to move/split onto another pane.
        if let Some(mut drag) = self.pane_drag.clone() {
            drag.cursor = event.position;
            if !drag.active && past_click_slop(drag.origin, event.position) {
                drag.active = true;
            }
            if drag.active {
                drag.target = self.pane_drag_target_at(drag.source_pane, event.position);
            }
            self.pane_drag = Some(drag);
            cx.notify();
            return;
        }
        // Dragging a split divider: set the split's ratio from the pointer's
        // position within the split's bounds (union of the panes under it).
        if let Some(drag) = self.resizing.clone() {
            let leaves = self
                .layout
                .node_at(&drag.path)
                .map(WindowLayout::leaves)
                .unwrap_or_default();
            let rects: Vec<Bounds<Pixels>> = leaves
                .iter()
                .filter_map(|id| {
                    self.pane_bounds
                        .iter()
                        .find(|(p, _)| p == id)
                        .map(|(_, b)| *b)
                })
                .collect();
            if let Some(area) = union_bounds(&rects) {
                let pos = event.position;
                let ratio = if drag.axis == SplitAxis::Vertical {
                    (f32::from(pos.y) - f32::from(area.top()))
                        / f32::from(area.size.height).max(1.0)
                } else {
                    (f32::from(pos.x) - f32::from(area.left()))
                        / f32::from(area.size.width).max(1.0)
                };
                if self.layout.set_ratio_at(&drag.path, ratio) {
                    cx.notify();
                }
            }
            return;
        }
        if self.terminal_drag.is_some() {
            self.terminal_selection_drag(event.position, cx);
            return;
        }
        let link_mod = if cfg!(target_os = "macos") {
            event.modifiers.platform
        } else {
            event.modifiers.control
        };
        if !link_mod && self.terminal_mouse_move_tracking(event.position, &event.modifiers) {
            return;
        }
        if self.terminal_mouse_move(event.position, link_mod, cx) {
            return;
        }
        if self.grid_mouse_move(event.position, cx)
            || self.hex_mouse_move(event.position, cx)
            || self.prose_mouse_move(event.position, cx)
        {
            return;
        }
        if self.is_selecting {
            // A special-buffer press stays a click until the pointer leaves
            // the slop; only then does it start selecting.
            if let Some(click) = &self.special_click {
                if !past_click_slop(click.origin, event.position) {
                    return;
                }
                self.special_click = None;
            }
            let offset = self.offset_for_position(event.position);
            self.select_to(offset, cx);
            self.evil_sync_mouse_selection();
            // If the pointer is near/past the top or bottom edge, keep scrolling
            // (and extending the selection) until it comes back inside or the
            // drag ends — driven by a self-rescheduling timer so it continues
            // even while the pointer is held still.
            self.autoscroll.pos = event.position;
            self.autoscroll.dy = self.drag_autoscroll_velocity(event.position);
            if self.autoscroll.dy != 0.0 && !self.autoscroll.active {
                self.autoscroll.active = true;
                self.schedule_drag_autoscroll(cx);
            }
            return;
        }
        // Hover: echo the diagnostic under the pointer (only over the selected
        // pane, so an adjacent pane's text doesn't show the wrong message).
        let over_selected = self
            .pane_at_position(event.position)
            .is_none_or(|p| p == self.selected_pane);
        let message = if over_selected {
            let offset = self.offset_for_position(event.position);
            self.diagnostic_at_offset(offset)
        } else {
            None
        };
        match message {
            Some(m) => {
                // Only re-render when the hovered message actually changes.
                let changed = self
                    .hover_message
                    .as_ref()
                    .is_none_or(|s| s.as_ref() != m.as_str());
                if changed {
                    self.status = m.clone().into();
                    self.hover_message = Some(m.into());
                    cx.notify();
                }
            }
            None => {
                if let Some(prev) = self.hover_message.take() {
                    if self.status == prev {
                        self.status = SharedString::default();
                    }
                    cx.notify();
                }
            }
        }
    }

    pub(in crate::editor) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = self.split_hold_pending {
            // `on_mouse_up_out` fires during capture when an occluded pane
            // header sits above the editor's hitbox; leave a release inside the
            // pressed split button itself for the button's own `on_mouse_up`.
            let released_on_split_btn = self
                .split_button_bounds
                .borrow()
                .get(&pending)
                .is_some_and(|b| b.contains(&event.position));
            if !released_on_split_btn {
                self.cancel_split_button_hold();
            }
        }
        if let Some(drag) = self.pane_drag.take() {
            if drag.active
                && let Some((target_pane, zone)) = drag.target
            {
                self.move_pane_to_split(drag.source_pane, target_pane, zone, cx);
            } else {
                cx.notify();
            }
        }
        self.grid_mouse_up(cx);
        self.hex_mouse_up();
        self.prose_mouse_up();
        self.is_selecting = false;
        // A special-buffer press that never became a drag is a click: run its
        // `mouse-1` binding now. Selecting has already stopped, so a binding
        // that switches panes cannot drag a selection along with it.
        if let Some(click) = self.special_click.take()
            && !past_click_slop(click.origin, event.position)
        {
            self.dispatch_recorded(&click.expr, cx);
        }
        // The autoscroll timer chain checks `is_selecting` and stops itself.
        self.autoscroll.dy = 0.0;
        self.resizing = None;
        // End any terminal drag (with OSC 133;B click-to-move) or mouse-tracked press.
        self.terminal_selection_end(event.position, &event.modifiers, cx);
        self.terminal_mouse_up(event.position, &event.modifiers);
    }

    /// Forward Right/Middle mouse presses to running terminals with mouse
    /// tracking enabled (no-op over non-terminal panes).
    pub(in crate::editor) fn on_terminal_aux_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_mouse_down(event.position, event.button, &event.modifiers, cx);
    }

    /// Forward Right/Middle mouse releases for tracked terminal presses.
    pub(in crate::editor) fn on_terminal_aux_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.terminal_mouse_up(event.position, &event.modifiers);
    }

    /// Update terminal link hover highlight immediately when Cmd (macOS) or
    /// Ctrl (Linux/Windows) is pressed or released while pointing at a URL.
    pub(in crate::editor) fn on_modifiers_changed(
        &mut self,
        event: &gpui::ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_drag.is_some() || self.context_menu_open() {
            return;
        }
        let link_mod = if cfg!(target_os = "macos") {
            event.modifiers.platform
        } else {
            event.modifiers.control
        };
        self.terminal_mouse_move(window.mouse_position(), link_mod, cx);
    }

    /// Per-tick vertical autoscroll velocity (signed pixels) for a drag-select,
    /// given the pointer position. Zero when the pointer is comfortably inside
    /// the text area; otherwise it ramps up the further past the edge the
    /// pointer is, so flicking well below the view scrolls faster than hugging
    /// the edge. Negative scrolls up, positive scrolls down.
    pub(in crate::editor) fn drag_autoscroll_velocity(&self, pos: Point<Pixels>) -> f32 {
        let Some(bounds) = self.last_bounds else {
            return 0.0;
        };
        let lh = f32::from(self.line_height).max(1.0);
        // Start scrolling once the pointer is within a line of the edge (so you
        // don't have to push fully past the window), ramping over ~4 lines.
        let margin = lh;
        let ramp = lh * 4.0;
        let min_speed = lh * 0.4;
        let max_speed = lh * 2.5;
        let speed = |over: f32| (min_speed + (over / ramp) * max_speed).min(max_speed);
        let y = f32::from(pos.y);
        let top = f32::from(bounds.top());
        let bottom = f32::from(bounds.bottom());
        if y > bottom - margin {
            speed(y - (bottom - margin))
        } else if y < top + margin {
            -speed((top + margin) - y)
        } else {
            0.0
        }
    }

    /// Schedule the next drag-autoscroll tick. Each tick re-checks that a drag
    /// is still active and the pointer is still off the edge; otherwise it stops
    /// the chain. Mirrors [`schedule_blink`]'s self-rescheduling timer.
    pub(in crate::editor) fn schedule_drag_autoscroll(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(Duration::from_millis(16));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |editor, cx| {
                if !editor.is_selecting || editor.autoscroll.dy == 0.0 {
                    editor.autoscroll.active = false;
                    return;
                }
                if editor.apply_drag_autoscroll(cx) {
                    editor.schedule_drag_autoscroll(cx);
                } else {
                    // Hit the top/bottom of the buffer — nothing left to reveal.
                    editor.autoscroll.active = false;
                }
            })
            .ok();
        })
        .detach();
    }

    /// Apply one autoscroll step: scroll by the current velocity, then re-extend
    /// the selection to the (now newly revealed) line under the last pointer
    /// position. Returns `false` when the view can't scroll any further in that
    /// direction, so the caller can stop the timer chain.
    pub(in crate::editor) fn apply_drag_autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        let vh = f32::from(self.viewport_height);
        let max = self.max_scroll_offset(vh);
        let cur = f32::from(self.active.scroll_offset);
        let next = (cur + self.autoscroll.dy).clamp(0.0, max);
        if (next - cur).abs() < 0.01 {
            return false;
        }
        self.active.scroll_offset = px(next);
        self.multiplexer_client_sync_active_scroll();
        // The pointer sits past the edge, so this hit-tests to the first/last
        // visible line; after the scroll + repaint that line has moved, so the
        // selection grows by roughly the scrolled distance each tick.
        let offset = self.offset_for_position(self.autoscroll.pos);
        self.select_to(offset, cx);
        cx.notify();
        true
    }

    pub(in crate::editor) fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        let line_height = window.line_height();
        let pixel_delta = event.delta.pixel_delta(line_height);
        // Over a grid pane, the wheel scrolls the grid (Cmd/Ctrl zooms).
        if self.grid_scroll(
            event.position,
            f32::from(pixel_delta.x),
            f32::from(pixel_delta.y),
            event.modifiers.platform || event.modifiers.control,
            event.modifiers.shift,
            cx,
        ) {
            return;
        }
        // Over a hex pane, the wheel scrolls its rows.
        if self.hex_scroll(event.position, f32::from(pixel_delta.y), cx) {
            return;
        }
        // Over a prose pane, smooth pixel scrolling.
        if self.prose_scroll(event.position, f32::from(pixel_delta.y), cx) {
            return;
        }
        // Over a terminal pane, forward wheel events when mouse tracking is
        // active (unless Shift is held); otherwise scroll the scrollback.
        if let Some(pane) = self.pane_at_position(event.position)
            && let Some(tid) = self.pane_terminal_id(pane)
        {
            let lines = self.terminal_wheel_lines(tid, event.delta, event.touch_phase, line_height);
            if lines != 0
                && !self.terminal_mouse_wheel(tid, event.position, lines, &event.modifiers)
            {
                self.terminal_scroll(tid, lines, cx);
            }
            return;
        }
        // `window.line_height()` above is only for the wheel's line→pixel delta
        // conversion; the scroll CLAMP uses the shared display-row helper (real
        // painted line height, folds collapsed) so the wheel can't over-scroll
        // into blank space below a folded buffer.
        let vh = f32::from(self.viewport_height);
        let max = self.max_scroll_offset(vh);
        // A downward wheel delta is negative, which scrolls content up.
        let dy = f32::from(pixel_delta.y);
        let raw = f32::from(self.active.scroll_offset) - dy;
        self.scroll_pinned_bottom = dy < 0.0 && max > 0.0 && raw >= max;
        let scroll = raw.clamp(0.0, max);
        self.active.scroll_offset = px(scroll);
        // Horizontal scrolling only when word-wrap is off (otherwise lines never
        // extend past the right edge). The clamp upper bound is generous — the
        // true line width isn't known here — and h-scroll is re-clamped to the
        // widest visible line during paint.
        if !self.word_wrap {
            let h = (f32::from(self.h_scroll_offset) - f32::from(pixel_delta.x)).max(0.0);
            self.h_scroll_offset = px(h);
        }
        self.multiplexer_client_sync_active_scroll();
        cx.notify();
    }

    /// Convert a wheel/trackpad scroll event over terminal `tid` into whole
    /// terminal rows, accumulating sub-line fractional pixel deltas across
    /// events so slow trackpad scrolling isn't dropped and streaming frame
    /// jitter doesn't distort scroll speed.
    pub(in crate::editor) fn terminal_wheel_lines(
        &mut self,
        tid: u64,
        delta: ScrollDelta,
        touch_phase: TouchPhase,
        fallback_line_height: Pixels,
    ) -> i32 {
        let term_line_h = self
            .terminal_geom
            .get(&tid)
            .map(|g| f32::from(g.cell_h))
            .filter(|&h| h > 0.0)
            .unwrap_or_else(|| f32::from(fallback_line_height).max(1.0));
        let delta_lines = match delta {
            ScrollDelta::Lines(pt) => pt.y,
            ScrollDelta::Pixels(pt) => f32::from(pt.y) / term_line_h,
        };
        let mut accum = match self.terminal_scroll_accum {
            Some((prev_id, v)) if prev_id == tid && touch_phase != TouchPhase::Started => v,
            _ => 0.0,
        };
        if (accum > 0.0 && delta_lines < 0.0) || (accum < 0.0 && delta_lines > 0.0) {
            accum = 0.0;
        }
        accum += delta_lines;
        let lines = accum.trunc() as i32;
        accum -= lines as f32;
        self.terminal_scroll_accum = if touch_phase == TouchPhase::Ended || accum == 0.0 {
            None
        } else {
            Some((tid, accum))
        };
        lines
    }
}

#[cfg(test)]
mod terminal_wheel_tests {
    use gpui::{AppContext, ScrollDelta, TestAppContext, TouchPhase, point, px};

    use super::*;

    #[gpui::test]
    fn terminal_wheel_accumulates_subline_pixels_and_resets_on_reversal(cx: &mut TestAppContext) {
        test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, _| {
            e.set_terminal_geometry(7, point(px(0.), px(0.)), px(9.), px(18.), 80, 24);

            // Three 6px trackpad events equal one 18px terminal row instead of rounding to 0.
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(6.))),
                    TouchPhase::Started,
                    px(24.),
                ),
                0
            );
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(6.))),
                    TouchPhase::Moved,
                    px(24.),
                ),
                0
            );
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(6.))),
                    TouchPhase::Moved,
                    px(24.),
                ),
                1
            );

            // Accumulate partial upward delta, then reverse direction: old remainder clears immediately.
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(12.))),
                    TouchPhase::Moved,
                    px(24.),
                ),
                0
            );
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(-18.))),
                    TouchPhase::Moved,
                    px(24.),
                ),
                -1
            );

            // TouchPhase::Ended clears any residual sub-line remainder.
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Pixels(point(px(0.), px(10.))),
                    TouchPhase::Ended,
                    px(24.),
                ),
                0
            );
            assert_eq!(e.terminal_scroll_accum, None);

            // Discrete line-wheel deltas translate directly to whole lines.
            assert_eq!(
                e.terminal_wheel_lines(
                    7,
                    ScrollDelta::Lines(point(0.0, 3.0)),
                    TouchPhase::Moved,
                    px(24.),
                ),
                3
            );
        });
    }

    #[gpui::test]
    fn terminal_scroll_wheel_stays_anchored_while_streaming_and_in_sync_output(
        cx: &mut TestAppContext,
    ) {
        use gpui::{Modifiers, ScrollWheelEvent, VisualContext, size};

        test_context(cx);
        let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
        let handle = vcx.window_handle();
        vcx.simulate_window_resize(handle, size(px(640.), px(240.)));
        ed.update(vcx, |e, cx| {
            e.run_script_blocking(
                r#"(make-terminal "*stream*" "/bin/sh" (list "-c" "sleep 30") "/tmp")"#,
                cx,
            );
        });
        for _ in 0..4 {
            ed.update(vcx, |_, cx| cx.notify());
            vcx.update(|window, _| window.refresh());
            vcx.run_until_parked();
        }

        let (tid, wheel_pos, cell_h) = ed.read_with(vcx, |e, _| {
            let t = e
                .terminals
                .values()
                .find(|t| t.buffer_name == "*stream*")
                .expect("terminal spawned");
            let pane_id = e.selected_pane;
            let bounds = e
                .pane_bounds
                .iter()
                .find(|(p, _)| *p == pane_id)
                .map(|(_, b)| *b)
                .expect("pane bounds painted");
            let ch = e
                .terminal_geom
                .get(&t.id)
                .map(|g| f32::from(g.cell_h))
                .unwrap_or(18.0);
            (
                t.id,
                point(bounds.left() + px(20.), bounds.top() + px(20.)),
                ch,
            )
        });

        // Populate scrollback with 40 lines.
        ed.read_with(vcx, |e, _| {
            let t = e.terminals.get(&tid).unwrap();
            let mut out = String::new();
            for i in 0..40 {
                out.push_str(&format!("out-{i:03}\r\n"));
            }
            t.session().feed_str(&out);
        });

        // Scroll up 4 lines via sub-line trackpad wheel events through `on_scroll_wheel`.
        let step_px = cell_h / 2.0;
        for step in 0..8 {
            let ev = ScrollWheelEvent {
                position: wheel_pos,
                delta: ScrollDelta::Pixels(point(px(0.), px(step_px))),
                modifiers: Modifiers::default(),
                touch_phase: if step == 0 {
                    TouchPhase::Started
                } else {
                    TouchPhase::Moved
                },
            };
            ed.update_in(vcx, |e, window, cx| e.on_scroll_wheel(&ev, window, cx));
        }

        let (offset_before, visible_before) = ed.read_with(vcx, |e, _| {
            let t = e.terminals.get(&tid).unwrap();
            (t.display_offset(), t.session().snapshot().visible_text())
        });
        assert_eq!(offset_before, 4);

        // Stream 15 more lines (including an in-flight Mode 2026 synchronized update).
        ed.read_with(vcx, |e, _| {
            let t = e.terminals.get(&tid).unwrap();
            for i in 40..50 {
                t.session().feed_str(&format!("out-{i:03}\r\n"));
            }
            t.session().feed_str("\x1b[?2026h");
            for i in 50..55 {
                t.session().feed_str(&format!("out-{i:03}\r\n"));
            }
        });

        let visible_during_bsu = ed.read_with(vcx, |e, _| {
            e.terminals
                .get(&tid)
                .unwrap()
                .session()
                .snapshot()
                .visible_text()
        });
        assert_eq!(visible_during_bsu, visible_before);

        // Scroll up 2 more lines *while* Mode 2026 is still active, then end Mode 2026.
        let ev = ScrollWheelEvent {
            position: wheel_pos,
            delta: ScrollDelta::Lines(point(0.0, 2.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        };
        ed.update_in(vcx, |e, window, cx| e.on_scroll_wheel(&ev, window, cx));
        let visible_scrolled_in_bsu = ed.read_with(vcx, |e, _| {
            e.terminals
                .get(&tid)
                .unwrap()
                .session()
                .snapshot()
                .visible_text()
        });
        assert_ne!(visible_scrolled_in_bsu, visible_before);

        ed.read_with(vcx, |e, _| {
            e.terminals
                .get(&tid)
                .unwrap()
                .session()
                .feed_str("\x1b[?2026l");
        });
        let visible_after_esu = ed.read_with(vcx, |e, _| {
            e.terminals
                .get(&tid)
                .unwrap()
                .session()
                .snapshot()
                .visible_text()
        });
        assert_eq!(visible_after_esu, visible_scrolled_in_bsu);

        // Clean up the spawned shell before the test finishes.
        ed.update(vcx, |e, cx| e.on_terminal_event(tid, TermEvent::Exit, cx));
    }
}
