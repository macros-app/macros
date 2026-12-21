//! Title-bar dropdown state, filtering, and keyboard/click interaction for [`Editor`].

use gpui::{Context, SharedString};

use super::*;

/// Key of the built-in buffer-list title-bar dropdown (`scheme/buffer-menu.scm`).
pub(crate) const BUFFER_DROPDOWN_KEY: &str = "Buffers";

impl Editor {
    // --- Title-bar dropdowns (buffer switcher + Scheme menus) ----------------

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
    /// right. When `show_buffer_dropdown` is false (`(set-option "buffer-dropdown" #f)`),
    /// the built-in `"Buffers"` menu is omitted while user-defined menus remain.
    pub fn titlebar_dropdown_views(&self, show_buffer_dropdown: bool) -> Vec<TitlebarDropdownView> {
        self.titlebar_dropdowns
            .iter()
            .filter(|d| {
                !d.items.is_empty() && (show_buffer_dropdown || d.key != BUFFER_DROPDOWN_KEY)
            })
            .map(|d| {
                let items = Self::titlebar_dropdown_filtered(d);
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
    /// its open state, filter, caret, and selection. A menu emptied of items
    /// stays in the list (hidden, and folded) so it keeps its slot.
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
        for d in &mut self.titlebar_dropdowns {
            let open = d.key == key && !d.open;
            Self::titlebar_dropdown_fold(d);
            d.open = open;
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

    /// Fold the menu named `key` if it is currently unfolded (e.g. when hidden
    /// via `(set-option "buffer-dropdown" #f)`).
    pub(super) fn titlebar_dropdown_close_key(&mut self, key: &str) {
        if let Some(d) = self.titlebar_dropdowns.iter_mut().find(|d| d.key == key)
            && d.open
        {
            Self::titlebar_dropdown_fold(d);
        }
    }

    /// Whether the title-bar dropdown `key` is registered with zero rows (e.g.
    /// hidden via `titlebar-menu-hide`).
    pub(super) fn titlebar_dropdown_is_empty(&self, key: &str) -> bool {
        self.titlebar_dropdowns
            .iter()
            .any(|d| d.key == key && d.items.is_empty())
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

    /// Typed text while a menu is open (routed from the IME, like Helm's
    /// filter): insert at the caret. The keyboard selection resets — the
    /// narrowed list has no highlight until arrows summon one (Enter still
    /// picks the top match).
    pub(super) fn titlebar_dropdown_input(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let at = Self::titlebar_dropdown_byte_at(&d.filter, d.cursor);
            d.filter.insert_str(at, text);
            d.cursor += text.chars().count();
            d.selected = None;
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

    /// Move the keyboard selection by `delta` within the filtered rows. The
    /// first press summons the highlight at the top row.
    pub(super) fn titlebar_dropdown_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(d) = self.titlebar_dropdown_open_mut() {
            let len = Self::titlebar_dropdown_filtered(d).len();
            if len == 0 {
                return;
            }
            let max = len - 1;
            d.selected = Some(match d.selected {
                None => 0,
                Some(s) => s.min(max).saturating_add_signed(delta).min(max),
            });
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
            callback: "switch-to-buffer".to_string(),
            trigger: SharedString::from(title),
            section: SharedString::from(title),
            placeholder: format!("Search {}…", title.to_lowercase()).into(),
            open: false,
            filter: String::new(),
            cursor: 0,
            selected: None,
        });
    }

    #[gpui::test]
    fn buffer_dropdown_option_and_toggle_control_visibility(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            publish_menu(e, BUFFER_DROPDOWN_KEY, &["main.rs", "*scratch*"], "main.rs");
            publish_menu(e, "Tools", &["Format"], "");

            // Default: both Buffers and user menus are visible.
            let show = cx.global::<crate::settings::Settings>().buffer_dropdown();
            assert!(show);
            let views = e.titlebar_dropdown_views(show);
            assert_eq!(views.len(), 2);
            assert_eq!(views[0].key, BUFFER_DROPDOWN_KEY);
            assert_eq!(views[0].trigger.as_ref(), "main.rs");

            // Unfold Buffers, then disable via SetOption("buffer-dropdown", #f):
            // it folds and disappears, while "Tools" stays visible.
            e.titlebar_dropdown_toggle(BUFFER_DROPDOWN_KEY, cx);
            assert!(e.titlebar_dropdown_open());
            e.apply_command(
                EditorCommand::SetOption(
                    "buffer-dropdown".into(),
                    crate::settings::OptionValue::Bool(false),
                ),
                cx,
            );
            assert!(!e.titlebar_dropdown_open());
            let show = cx.global::<crate::settings::Settings>().buffer_dropdown();
            assert!(!show);
            let views = e.titlebar_dropdown_views(show);
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].key, "Tools");

            // M-x buffer-dropdown-mode turns it back on.
            e.apply_command(EditorCommand::ToggleBufferDropdown, cx);
            let show = cx.global::<crate::settings::Settings>().buffer_dropdown();
            assert!(show);
            assert_eq!(e.titlebar_dropdown_views(show).len(), 2);

            // Toggling again turns it off and folds if open.
            e.titlebar_dropdown_toggle(BUFFER_DROPDOWN_KEY, cx);
            assert!(e.titlebar_dropdown_open());
            e.apply_command(EditorCommand::ToggleBufferDropdown, cx);
            assert!(!e.titlebar_dropdown_open());
            assert!(!cx.global::<crate::settings::Settings>().buffer_dropdown());
        });
    }

    #[gpui::test]
    fn buffer_list_update_hook_tracks_create_switch_rename_and_kill(cx: &mut TestAppContext) {
        use crate::editor::test_harness::headless_settle;

        crate::editor::test_context(cx);
        let ed = cx.new(Editor::new);
        ed.update(cx, |e, cx| {
            e.run_script_blocking(include_str!("../../scheme/core.scm"), cx);
            e.run_script_blocking(include_str!("../../scheme/titlebar-menu.scm"), cx);
            e.run_script_blocking(include_str!("../../scheme/buffer-menu.scm"), cx);
        });
        headless_settle(&ed, cx, 4);

        // Initial startup buffer (*scratch*) is already published.
        ed.read_with(cx, |e, _| {
            let views = e.titlebar_dropdown_views(true);
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].key, BUFFER_DROPDOWN_KEY);
            assert_eq!(views[0].trigger.as_ref(), "*scratch*");
        });

        // Create a new buffer: `buffer-list-update-hook` updates the dropdown automatically.
        ed.update(cx, |e, _| {
            e.switch_to_doc(make_document("alpha.rs".into(), None, "fn a() {}\n"));
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, _| {
            let views = e.titlebar_dropdown_views(true);
            let labels: Vec<&str> = views[0].items.iter().map(|(_, s)| s.as_ref()).collect();
            assert_eq!(labels, ["alpha.rs", "*scratch*"]);
            assert_eq!(views[0].active.as_ref(), "alpha.rs");
            assert_eq!(views[0].trigger.as_ref(), "alpha.rs");
        });

        // Clicking "*scratch*" in the dropdown switches to it and updates the trigger.
        ed.update(cx, |e, cx| {
            e.titlebar_dropdown_click(BUFFER_DROPDOWN_KEY, 1, cx);
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, _| {
            assert_eq!(e.buffer_name(), "*scratch*");
            let views = e.titlebar_dropdown_views(true);
            assert_eq!(views[0].trigger.as_ref(), "*scratch*");
            assert_eq!(views[0].active.as_ref(), "*scratch*");
        });

        // Rename active buffer.
        ed.update(cx, |e, cx| {
            e.rename_buffer("notes.txt", cx);
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, _| {
            let views = e.titlebar_dropdown_views(true);
            let labels: Vec<&str> = views[0].items.iter().map(|(_, s)| s.as_ref()).collect();
            assert_eq!(labels, ["notes.txt", "alpha.rs"]);
            assert_eq!(views[0].trigger.as_ref(), "notes.txt");
        });

        // Kill inactive buffer (killing also echoes into `*Messages*`).
        ed.update(cx, |e, cx| {
            e.kill_buffer_named("alpha.rs", cx);
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, _| {
            let views = e.titlebar_dropdown_views(true);
            let labels: Vec<&str> = views[0].items.iter().map(|(_, s)| s.as_ref()).collect();
            assert!(
                !labels.contains(&"alpha.rs"),
                "killed buffer stayed: {labels:?}"
            );
            assert!(
                labels.contains(&"notes.txt"),
                "active buffer missing: {labels:?}"
            );
            assert_eq!(views[0].trigger.as_ref(), "notes.txt");
        });

        // Hide via `(titlebar-menu-hide "Buffers")`, then re-show via `ToggleBufferDropdown`.
        ed.update(cx, |e, cx| {
            e.run_script_blocking(r#"(titlebar-menu-hide "Buffers")"#, cx);
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, cx| {
            let show = cx.global::<crate::settings::Settings>().buffer_dropdown();
            assert!(!show);
            assert!(e.titlebar_dropdown_views(show).is_empty());
        });
        ed.update(cx, |e, cx| {
            e.apply_command(EditorCommand::ToggleBufferDropdown, cx);
        });
        headless_settle(&ed, cx, 4);
        ed.read_with(cx, |e, cx| {
            let show = cx.global::<crate::settings::Settings>().buffer_dropdown();
            assert!(show);
            let views = e.titlebar_dropdown_views(show);
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].trigger.as_ref(), "notes.txt");
        });
    }
}
