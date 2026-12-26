//! Title-bar dropdown state, filtering, and keyboard/click interaction for [`Editor`].

use gpui::{Context, SharedString};

use super::*;

/// Maximum visible rows in a title-bar dropdown before it begins to scroll.
pub(crate) const TITLEBAR_DROPDOWN_MAX_ROWS: usize = 10;
/// Fixed height (px) of one item row in a title-bar dropdown.
pub(crate) const TITLEBAR_DROPDOWN_ROW_HEIGHT: f32 = 24.0;
/// Fixed height (px) of the search bar at the top of a title-bar dropdown.
pub(crate) const TITLEBAR_DROPDOWN_SEARCH_HEIGHT: f32 = 30.0;
/// Fixed height (px) of the dim section heading above the rows.
pub(crate) const TITLEBAR_DROPDOWN_SECTION_HEIGHT: f32 = 22.0;
/// Vertical chrome overhead (px): top/bottom borders (2) + bottom padding (4) +
/// bottom viewport margin (12) so the menu never clips past the window edge.
const TITLEBAR_DROPDOWN_CHROME_PADDING: f32 = 18.0;

/// Maximum rows a title-bar dropdown can show without scrolling in a window of
/// height `window_height` when anchored `top_offset` px from the top: the
/// lesser of [`TITLEBAR_DROPDOWN_MAX_ROWS`] (10) and however many rows fit on
/// screen (at least 1).
pub(crate) fn titlebar_dropdown_max_rows(window_height: f32, top_offset: f32) -> usize {
    let chrome = top_offset
        + TITLEBAR_DROPDOWN_SEARCH_HEIGHT
        + TITLEBAR_DROPDOWN_SECTION_HEIGHT
        + TITLEBAR_DROPDOWN_CHROME_PADDING;
    let available = (window_height - chrome).max(0.0);
    let screen_rows = (available / TITLEBAR_DROPDOWN_ROW_HEIGHT).floor().max(1.0) as usize;
    screen_rows.min(TITLEBAR_DROPDOWN_MAX_ROWS)
}

/// Maximum vertical scroll offset (px) for `item_count` rows in a viewport of
/// `max_visible` rows (`0.0` when all rows fit).
pub(crate) fn titlebar_dropdown_max_scroll(item_count: usize, max_visible: usize) -> f32 {
    let max_visible = max_visible.max(1);
    if item_count <= max_visible {
        0.0
    } else {
        (item_count - max_visible) as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT
    }
}

impl Editor {
    // --- Title-bar dropdowns (perspectives + Scheme menus) -------------------

    /// The rows surviving `filter` as `(original_index, label)` — the shared
    /// definition of "visible" for rendering, arrow keys, and Enter.
    pub(super) fn titlebar_dropdown_filtered(
        d: &TitlebarDropdownState,
    ) -> Vec<(usize, SharedString)> {
        let needle = d.filter.to_lowercase();
        d.items
            .iter()
            .enumerate()
            .filter(|(_, label)| needle.is_empty() || label.to_lowercase().contains(&needle))
            .map(|(index, label)| (index, label.clone()))
            .collect()
    }

    /// The unfolded title-bar menu, if any (at most one is open at a time).
    pub(super) fn titlebar_dropdown_open_mut(&mut self) -> Option<&mut TitlebarDropdownState> {
        self.titlebar_dropdowns.iter_mut().find(|d| d.open)
    }

    /// Fold `d` and clear its transient search state.
    pub(super) fn titlebar_dropdown_fold(d: &mut TitlebarDropdownState) {
        d.open = false;
        d.filter.clear();
        d.cursor = 0;
        d.selected = None;
        d.scroll_offset = 0.0;
    }

    /// Whether a title-bar dropdown menu is currently unfolded (and thus
    /// modal: editing keys belong to its search field, not the buffer).
    pub(super) fn titlebar_dropdown_open(&self) -> bool {
        self.titlebar_dropdowns.iter().any(|d| d.open)
    }

    /// Byte offset of char index `cursor` in `filter` (caret ops are
    /// char-indexed; `String` mutation wants bytes).
    pub(super) fn titlebar_dropdown_byte_at(filter: &str, cursor: usize) -> usize {
        filter
            .char_indices()
            .nth(cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(filter.len())
    }

    /// Render snapshots of the visible (non-empty) title-bar menus, left to
    /// right. `max_visible` caps visible rows (see [`titlebar_dropdown_max_rows`]).
    pub fn titlebar_dropdown_views(&self, max_visible: usize) -> Vec<TitlebarDropdownView> {
        let max_visible = max_visible.max(1);
        self.titlebar_dropdown_max_visible.set(max_visible);
        self.titlebar_dropdowns
            .iter()
            .filter(|d| !d.items.is_empty())
            .map(|d| {
                let items = Self::titlebar_dropdown_filtered(d);
                let max_scroll = titlebar_dropdown_max_scroll(items.len(), max_visible);
                TitlebarDropdownView {
                    key: d.key.clone(),
                    trigger: if d.active.is_empty() {
                        d.trigger.clone()
                    } else {
                        d.active.clone()
                    },
                    section: d.section.clone(),
                    placeholder: d.placeholder.clone(),
                    selected: d.selected.map(|s| s.min(items.len().saturating_sub(1))),
                    scroll_offset: d.scroll_offset.clamp(0.0, max_scroll),
                    max_visible,
                    items,
                    active: d.active.clone(),
                    open: d.open,
                    filter: d.filter.clone(),
                    cursor: d.cursor.min(d.filter.chars().count()),
                }
            })
            .collect()
    }

    /// Insert or replace the menu keyed `state.key`, keeping its position
    /// and — when it is unfolded (a find-file-hook re-publishing mid-browse) —
    /// its open state, filter, caret, selection, and scroll position. A menu
    /// emptied of items stays in the list (hidden, and folded) so it keeps its
    /// slot.
    pub(super) fn titlebar_dropdown_publish(&mut self, mut state: TitlebarDropdownState) {
        match self
            .titlebar_dropdowns
            .iter()
            .position(|d| d.key == state.key)
        {
            Some(i) => {
                let old = &self.titlebar_dropdowns[i];
                if !state.items.is_empty() {
                    state.open = old.open;
                    state.filter = old.filter.clone();
                    state.cursor = old.cursor;
                    state.selected = old.selected;
                    state.scroll_offset = old.scroll_offset;
                }
                self.titlebar_dropdowns[i] = state;
            }
            None => self.titlebar_dropdowns.push(state),
        }
    }

    /// A click on the trigger for dropdown `key`: unfold or fold its menu,
    /// folding any other. The search field starts empty on every unfold, and
    /// no row is highlighted until an arrow key summons the keyboard selection.
    pub fn titlebar_dropdown_toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        let max_visible = self.titlebar_dropdown_max_visible.get().max(1);
        for d in &mut self.titlebar_dropdowns {
            let open = d.key == key && !d.open;
            Self::titlebar_dropdown_fold(d);
            d.open = open;
            if open && !d.active.is_empty() {
                let max_scroll = titlebar_dropdown_max_scroll(d.items.len(), max_visible);
                if let Some(pos) = d.items.iter().position(|item| *item == d.active) {
                    let viewport_h = max_visible as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                    let row_bottom = (pos + 1) as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                    if row_bottom > viewport_h {
                        d.scroll_offset = (row_bottom - viewport_h).min(max_scroll);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Fold the open menu without selecting (backdrop click, Escape, C-g).
    pub fn titlebar_dropdown_close(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            Self::titlebar_dropdown_fold(d);
            cx.notify();
        }
    }

    /// A click on the row for item `index` (an index into the FULL item list,
    /// as carried by the filtered view) of dropdown `key`: fold the menu, then
    /// run the row's own command if it has one, else hand the row's label to
    /// the dropdown's callback (e.g. `(perspective-select "macros")`),
    /// mirroring `transient_click`'s close-then-dispatch shape.
    pub fn titlebar_dropdown_click(&mut self, key: &str, index: usize, cx: &mut Context<Self>) {
        let Some(d) = self.titlebar_dropdowns.iter_mut().find(|d| d.key == key) else {
            return;
        };
        let Some(item) = d.items.get(index).cloned() else {
            return;
        };
        Self::titlebar_dropdown_fold(d);
        let command = d.commands.get(index).filter(|c| !c.is_empty()).cloned();
        let callback = d.callback.clone();
        cx.notify();
        match command {
            Some(command) => self.script.dispatch_action(&command, None),
            None => self.script.dispatch_action(&callback, Some(item.as_ref())),
        }
    }

    /// Scroll the open dropdown `key` vertically by `delta_y` pixels (negative
    /// scrolls down, matching `ScrollWheelEvent::delta`).
    pub fn titlebar_dropdown_scroll(
        &mut self,
        key: &str,
        delta_y: f32,
        max_visible: usize,
        cx: &mut Context<Self>,
    ) {
        let max_visible = max_visible.max(1);
        self.titlebar_dropdown_max_visible.set(max_visible);
        let Some(d) = self
            .titlebar_dropdowns
            .iter_mut()
            .find(|d| d.key == key && d.open)
        else {
            return;
        };
        let len = Self::titlebar_dropdown_filtered(d).len();
        let max_scroll = titlebar_dropdown_max_scroll(len, max_visible);
        let next = (d.scroll_offset - delta_y).clamp(0.0, max_scroll);
        if (next - d.scroll_offset).abs() > f32::EPSILON {
            d.scroll_offset = next;
            cx.notify();
        }
    }

    /// Typed text while a menu is open (routed from the IME, like Helm's
    /// filter): insert at the caret. The keyboard selection and scroll reset —
    /// the narrowed list starts at the top with no highlight until arrows
    /// summon one (Enter still picks the top match).
    pub(super) fn titlebar_dropdown_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.insert_str(at, text);
            d.cursor += text.chars().count();
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Backspace in the search field: delete the char before the caret.
    pub(super) fn titlebar_dropdown_backspace(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut()
            && d.cursor > 0
        {
            d.cursor -= 1;
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.remove(at);
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Forward delete in the search field: delete the char under the caret.
    pub(super) fn titlebar_dropdown_delete(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut()
            && d.cursor < d.filter.chars().count()
        {
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.remove(at);
            d.selected = None;
            d.scroll_offset = 0.0;
            cx.notify();
        }
    }

    /// Move the search-field caret by `delta` chars (Left/Right), clamped.
    pub(super) fn titlebar_dropdown_cursor_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let max = d.filter.chars().count();
            d.cursor = d.cursor.min(max).saturating_add_signed(delta).min(max);
            cx.notify();
        }
    }

    /// Place the search-field caret at char index `pos` (a click on the field,
    /// or Home/End via 0 / `usize::MAX`), clamped to the text.
    pub fn titlebar_dropdown_cursor_set(&mut self, pos: usize, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            d.cursor = pos.min(d.filter.chars().count());
            cx.notify();
        }
    }

    /// Move the keyboard selection by `delta` within the filtered rows,
    /// scrolling to keep the selected row in view. The first press summons the
    /// highlight at the top row.
    pub(super) fn titlebar_dropdown_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let max_visible = self.titlebar_dropdown_max_visible.get().max(1);
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let len = Self::titlebar_dropdown_filtered(d).len();
            if len == 0 {
                return;
            }
            let max = len - 1;
            let next = match d.selected {
                None => 0,
                Some(s) => s.min(max).saturating_add_signed(delta).min(max),
            };
            d.selected = Some(next);
            let max_scroll = titlebar_dropdown_max_scroll(len, max_visible);
            let viewport_h = max_visible as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let row_top = next as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let row_bottom = row_top + TITLEBAR_DROPDOWN_ROW_HEIGHT;
            let mut scroll = d.scroll_offset.clamp(0.0, max_scroll);
            if row_top < scroll {
                scroll = row_top;
            } else if row_bottom > scroll + viewport_h {
                scroll = (row_bottom - viewport_h).min(max_scroll);
            }
            d.scroll_offset = scroll;
            cx.notify();
        }
    }

    /// Enter: pick the keyboard-selected row, or — with no selection but a
    /// non-empty filter — the top match (type-and-enter, the picker idiom).
    pub(super) fn titlebar_dropdown_select_current(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.titlebar_dropdowns.iter().find(|d| d.open) else {
            return;
        };
        let items = Self::titlebar_dropdown_filtered(d);
        let row = match d.selected {
            Some(s) => Some(s.min(items.len().saturating_sub(1))),
            None if !d.filter.is_empty() => Some(0),
            None => None,
        };
        if let Some(row) = row
            && let Some((index, _)) = items.get(row)
        {
            let (key, index) = (d.key.clone(), *index);
            self.titlebar_dropdown_click(&key, index, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn publish_menu(e: &mut Editor, title: &str, items: &[&str], active: &str) {
        e.titlebar_dropdown_publish(TitlebarDropdownState {
            key: title.to_string(),
            items: items.iter().map(|s| SharedString::from(*s)).collect(),
            commands: vec![String::new(); items.len()],
            active: SharedString::from(active),
            callback: "perspective-select".to_string(),
            trigger: SharedString::from(title),
            section: SharedString::from(title),
            placeholder: format!("Search {}…", title.to_lowercase()).into(),
            open: false,
            filter: String::new(),
            cursor: 0,
            selected: None,
            scroll_offset: 0.0,
        });
    }

    #[test]
    fn max_rows_caps_at_ten_and_adapts_to_short_windows() {
        let top = 38.0;
        // Tall screen: capped at 10 rows.
        assert_eq!(
            titlebar_dropdown_max_rows(900.0, top),
            TITLEBAR_DROPDOWN_MAX_ROWS
        );
        // Short screen (260px - 108px chrome = 152px => 6 rows of 24px).
        assert_eq!(titlebar_dropdown_max_rows(260.0, top), 6);
        // Tiny screen never drops below 1 row.
        assert_eq!(titlebar_dropdown_max_rows(100.0, top), 1);

        // Exactly max_visible rows fit without scrolling; one more starts scrolling.
        assert_eq!(titlebar_dropdown_max_scroll(10, 10), 0.0);
        assert_eq!(
            titlebar_dropdown_max_scroll(11, 10),
            TITLEBAR_DROPDOWN_ROW_HEIGHT
        );
        assert_eq!(
            titlebar_dropdown_max_scroll(7, 6),
            TITLEBAR_DROPDOWN_ROW_HEIGHT
        );
    }

    #[gpui::test]
    fn dropdown_scrolls_with_wheel_arrows_filter_and_resize(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        let key = "Projects";
        let names: Vec<String> = (0..15).map(|i| format!("proj-{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        ed.update(cx, |e, cx| {
            publish_menu(e, key, &refs, "proj-00");
            e.titlebar_dropdown_toggle(key, cx);

            let views = e.titlebar_dropdown_views(TITLEBAR_DROPDOWN_MAX_ROWS);
            assert_eq!(views[0].max_visible, 10);
            assert_eq!(views[0].scroll_offset, 0.0);

            // Wheel scroll down (negative delta_y) and clamp at bottom/top.
            e.titlebar_dropdown_scroll(key, -48.0, 10, cx);
            assert_eq!(e.titlebar_dropdown_views(10)[0].scroll_offset, 48.0);
            e.titlebar_dropdown_scroll(key, -1000.0, 10, cx);
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                5.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
            e.titlebar_dropdown_scroll(key, 1000.0, 10, cx);
            assert_eq!(e.titlebar_dropdown_views(10)[0].scroll_offset, 0.0);

            // Keyboard Down past row 9 scrolls to keep the selected row in view.
            for _ in 0..12 {
                e.titlebar_dropdown_move(1, cx);
            }
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.selected, Some(11));
            assert_eq!(view.scroll_offset, 2.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT);

            // Keyboard Up back to row 0 scrolls back to top.
            for _ in 0..11 {
                e.titlebar_dropdown_move(-1, cx);
            }
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.selected, Some(0));
            assert_eq!(view.scroll_offset, 0.0);

            // Filtering resets scroll_offset and disables scrolling when <= max_visible.
            e.titlebar_dropdown_scroll(key, -72.0, 10, cx);
            e.titlebar_dropdown_input("1", cx); // matches proj-01, proj-10..proj-14 (6 items)
            let view = &e.titlebar_dropdown_views(10)[0];
            assert_eq!(view.items.len(), 6);
            assert_eq!(view.scroll_offset, 0.0);

            // Clear filter, shrink screen cap to 5 rows, scroll to bottom, then expand back to 10.
            e.titlebar_dropdown_backspace(cx);
            e.titlebar_dropdown_scroll(key, -1000.0, 5, cx);
            assert_eq!(
                e.titlebar_dropdown_views(5)[0].scroll_offset,
                10.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                5.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );

            // Re-opening a menu whose active item is past row 10 scrolls it into view.
            publish_menu(e, key, &refs, "proj-13");
            e.titlebar_dropdown_close(cx);
            e.titlebar_dropdown_toggle(key, cx);
            assert_eq!(
                e.titlebar_dropdown_views(10)[0].scroll_offset,
                4.0 * TITLEBAR_DROPDOWN_ROW_HEIGHT
            );
        });
    }
}
