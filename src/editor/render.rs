//! GPUI `Focusable`, `Render`, and `EntityInputHandler` implementations for [`Editor`].

use std::ops::Range;

use gpui::{
    App, Bounds, Context, EntityInputHandler, FocusHandle, Focusable, MouseButton, Pixels, Point,
    SharedString, UTF16Selection, Window, div, px,
};

use crate::buffer::utf16_to_byte_in;
use crate::theme::Theme;

use super::*;

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_handle = Some(window.window_handle());
        // Every window change (command, mouse drag, Scheme) ends in a render.
        self.winner_observe(cx);
        // Observe window focus once, so the cursor only blinks while the window
        // is active. Seed the current state here; the observer handles later
        // activate/deactivate changes.
        if self.blink.observer.is_none() {
            self.blink.window_active = window.is_window_active();
            self.blink.observer =
                Some(cx.observe_window_activation(window, |editor, window, cx| {
                    editor.set_window_active(window.is_window_active(), cx);
                }));
        }
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        self.sync_terminal_color_scheme(cx);
        // Font size / line height are Scheme-configurable via `(set-option ...)`;
        // the custom element inherits them from `window.text_style()`.
        let settings = cx.global::<crate::settings::Settings>();
        let font_size = settings.font_size();
        let line_height = settings.line_height();
        let font = settings.font();
        div()
            .key_context("Editor")
            .track_focus(&self.focus_handle)
            .size_full()
            .text_color(foreground)
            .font(font)
            .text_size(px(font_size))
            .line_height(px(line_height))
            .on_action(cx.listener(Self::act_backspace))
            .on_action(cx.listener(Self::act_delete))
            .on_action(cx.listener(Self::act_left))
            .on_action(cx.listener(Self::act_right))
            .on_action(cx.listener(Self::act_up))
            .on_action(cx.listener(Self::act_down))
            .on_action(cx.listener(Self::act_home))
            .on_action(cx.listener(Self::act_end))
            .on_action(cx.listener(Self::act_newline))
            .on_action(cx.listener(Self::act_tab))
            .on_action(cx.listener(Self::act_select_left))
            .on_action(cx.listener(Self::act_select_right))
            .on_action(cx.listener(Self::act_select_all))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(Self::on_terminal_aux_mouse_down),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(Self::on_terminal_aux_mouse_up),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(Self::on_terminal_aux_mouse_up),
            )
            // `on_mouse_up` only fires when the release lands inside the editor's
            // hitbox (gpui gates it on `hitbox.is_hovered`). A drag that ends
            // past the text edge, over the mode line/another pane, or outside the
            // window would otherwise never clear `is_selecting`, so highlighting
            // would keep following the pointer after release. `on_mouse_up_out`
            // catches exactly those releases (macOS keeps delivering the up to
            // the capturing window even outside its bounds).
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(
                MouseButton::Middle,
                cx.listener(Self::on_terminal_aux_mouse_up),
            )
            .on_mouse_up_out(
                MouseButton::Right,
                cx.listener(Self::on_terminal_aux_mouse_up),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            // Open files dragged onto the window from the OS. gpui turns an
            // external file drop into an `ExternalPaths` drag, so a plain
            // `on_drop` of that type fires once the user releases over us.
            .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_files))
            .when(self.pane_drag.as_ref().is_some_and(|d| d.active), |d| {
                d.cursor(CursorStyle::ClosedHand)
            })
            .child(self.render_active_layout(cx))
            .when_some(self.render_pane_drag_ghost(cx), |d, ghost| d.child(ghost))
    }
}

impl Editor {
    /// Typed text (the IME's `replace_text_in_range`, minus the window) —
    /// also how `:normal` replays printable keys in Insert state.
    pub(super) fn type_text(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu_open() {
            self.context_menu_close(cx);
            return;
        }
        if self.titlebar_dropdown_open() {
            self.titlebar_dropdown_input(new_text, cx);
            return;
        }
        if self.helm.is_some() {
            self.helm_input(new_text, cx);
            return;
        }
        if self.minibuffer.is_some() {
            self.mb_insert(new_text, cx);
            return;
        }
        if self.grid_type_text(new_text, cx) {
            return; // grid: the cell editor (or spreadsheet typing) took it
        }
        if self.evil_intercepts() {
            return; // Normal/Visual: plain keys are commands, not text
        }
        if self.transient.is_some() || self.active.special.is_some() {
            return; // modal transient / read-only special buffer: never insert
        }
        if !self.pending_keys.is_empty() {
            return; // mid key-sequence; ignore stray text the platform may emit
        }
        // universal-argument (Emacs `C-u N` then a literal char): insert it N
        // times. Repeat up front so a recorded keyboard macro replays the full
        // text and electric-pair / completion see the final string.
        let repeated;
        let new_text = match self.uarg.pending.take() {
            Some(n) if n > 1 => {
                self.status = SharedString::default();
                repeated = new_text.repeat(n as usize);
                repeated.as_str()
            }
            _ => new_text,
        };
        // While avy hints are showing, the next printable key picks a hint: hand
        // it to Scheme's `avy-pick` and consume it (never self-insert).
        if !self.avy_hints.is_empty() {
            self.avy_hints.clear();
            cx.notify();
            self.script.dispatch_action("avy-pick", Some(new_text));
            return;
        }
        // Record self-inserted text into an in-progress keyboard macro.
        self.record_event(MacroEvent::Text(new_text.to_string()));

        let range = range_utf16
            .as_ref()
            .map(|r| self.active.buffer.range_from_utf16(r))
            .or_else(|| self.active.marked_range.clone())
            .unwrap_or_else(|| self.active.selected_range.clone());

        // multiple-cursors: replicate the typed text at every cursor.
        if self.has_extra_cursors() && range.is_empty() {
            self.multi_insert(new_text, cx);
            return;
        }

        // overwrite-mode: typed text replaces what follows point (and skips
        // electric-pair, which would insert rather than overwrite).
        let overwritten = self.overwrite_range(range.clone(), new_text);
        let overwriting = overwritten != range;
        let range = overwritten;

        // electric-pair-mode: handle a single typed delimiter specially.
        if self.electric_pair
            && !overwriting
            && new_text.chars().count() == 1
            && self.electric_pair_insert(&range, new_text, cx)
        {
            return;
        }

        let cursor = self.edit(range, new_text);
        self.collapse_to(cursor);
        if matches!(new_text, "}" | "]" | ")") {
            self.electric_closer_reindent(cx);
        }
        self.ensure_cursor_visible();
        // A trigger character (e.g. `.`) always starts a fresh completion, even
        // mid-word with a popup already open — otherwise typing `List.` would just
        // refilter (and drop) the `List` popup instead of requesting members.
        let triggers = cx
            .global::<crate::settings::Settings>()
            .completion_trigger_chars(self.active_language().as_deref());
        let trigger = new_text.chars().count() == 1
            && new_text
                .chars()
                .next()
                .is_some_and(|c| self.lsp_trigger_char(c, &triggers));
        if trigger {
            self.completion_popup = None;
            self.completion_auto_pending = false;
            self.maybe_auto_complete(new_text, cx);
        } else if self.completion_popup.is_some() {
            self.popup_refilter(cx);
        } else {
            self.maybe_auto_complete(new_text, cx);
        }
        cx.notify();
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = clamp_range(
            self.active.buffer.range_from_utf16(&range_utf16),
            self.active.buffer.len(),
        );
        actual_range.replace(self.active.buffer.range_to_utf16(&range));
        Some(self.active.buffer.slice_to_string(range))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self
                .active
                .buffer
                .range_to_utf16(&self.active.selected_range),
            reversed: self.active.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.active
            .marked_range
            .as_ref()
            .map(|range| self.active.buffer.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.active.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.type_text(range_utf16, new_text, cx);
        self.anvil_eldoc_tick();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The same routing `replace_text_in_range` does. Composition (dead keys,
        // CJK IMEs) goes through THIS entry point, so a filter surface missing
        // here doesn't just lose the composed text — it lands the text in the
        // buffer underneath the popup. IME composition isn't tracked in any of
        // these single-line fields; treat it as a direct insert of the text so
        // far, matching the minibuffer's long-standing behavior.
        if self.context_menu_open() {
            self.context_menu_close(cx);
            return;
        }
        if self.titlebar_dropdown_open() {
            self.titlebar_dropdown_input(new_text, cx);
            return;
        }
        if self.helm.is_some() {
            self.helm_input(new_text, cx);
            return;
        }
        if self.minibuffer.is_some() {
            self.mb_insert(new_text, cx);
            return;
        }
        if self.grid_type_text(new_text, cx) {
            return;
        }
        // Surfaces where plain keys are never text: evil Normal/Visual (they're
        // commands), a modal transient, and read-only special buffers.
        if self.evil_intercepts() || self.transient.is_some() || self.active.special.is_some() {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.active.buffer.range_from_utf16(r))
            .or_else(|| self.active.marked_range.clone())
            .unwrap_or_else(|| self.active.selected_range.clone());

        let start = range.start;
        let before = self.active.buffer.len();
        self.edit(range.clone(), new_text);
        if self.active.buffer.len() + range.len() != before + new_text.len() {
            return; // refused (read-only text): no composition to track
        }
        self.active.marked_range = (!new_text.is_empty()).then(|| start..start + new_text.len());
        // The IME's selection is in UTF-16 units *within `new_text`*, not the
        // buffer: convert against the composed text itself.
        self.active.selected_range = new_selected_range_utf16.as_ref().map_or_else(
            || {
                let cursor = start + new_text.len();
                cursor..cursor
            },
            |r| {
                start + utf16_to_byte_in(new_text, r.start)
                    ..start + utf16_to_byte_in(new_text, r.end)
            },
        );
        self.active.mark_active = false;
        self.rect_mark = false;
        self.ensure_cursor_visible();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.active.buffer.range_from_utf16(&range_utf16);
        let row = self.line_index_at(range.start)?;
        let line = self.lines.get(row)?;
        // Real painted height (see `offset_for_position`): `window.line_height()`
        // is the unstyled default here and would put the caret rect on the wrong
        // wrapped row (`position_for_index` lays rows out at `ix * line_height`).
        let lh = self.line_height;
        let pos = line
            .wrapped
            .position_for_index(line.to_display(range.start - line.range.start), lh)
            .unwrap_or_default();
        let x = element_bounds.left() + pos.x - self.h_scroll_offset + line.indent;
        let top = element_bounds.top() + line.top + pos.y;
        Some(Bounds::from_corners(point(x, top), point(x, top + lh)))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let offset = self.offset_for_position(point);
        Some(self.active.buffer.offset_to_utf16(offset))
    }
}

/// Clamp a byte range to `[0, len]` and keep it well-ordered.
pub(super) fn clamp_range(range: Range<usize>, len: usize) -> Range<usize> {
    let start = range.start.min(len);
    let end = range.end.min(len).max(start);
    start..end
}
