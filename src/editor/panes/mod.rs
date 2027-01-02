//! Window/pane (split) methods for [`Editor`], plus the split-layout tree
//! ([`WindowLayout`]) and its methods.

mod header;
mod layout;
#[cfg(test)]
mod tests;

pub(crate) use header::{PANE_ICON_TOOLTIP_DELAY, pane_icon_tooltip, pane_text_tooltip};
pub use layout::SplitAxis;
pub(in crate::editor) use layout::{Child, Dir, WindowLayout, drop_zone_for_point, union_bounds};

use super::*;

/// Whether `mode` names the dired file-tree sidebar mode (`dired-sidebar` or
/// `dired-sidebar-mode`, case-insensitive).
fn is_dired_sidebar_mode(mode: &str) -> bool {
    let trimmed = mode.trim();
    trimmed.eq_ignore_ascii_case("dired-sidebar")
        || trimmed.eq_ignore_ascii_case("dired-sidebar-mode")
}

/// Whether `doc` is the dired file-tree view buffer (`*dired-sidebar*` /
/// `dired-sidebar-mode`), which uses a minimal buffer title bar with only its
/// left icon (no title text) and a single top-right close (`x`) button.
pub(in crate::editor) fn is_dired_file_tree_doc(doc: &Document) -> bool {
    if doc.special.as_deref().is_some_and(is_dired_sidebar_mode)
        || is_dired_sidebar_mode(doc.modes.major())
    {
        return true;
    }
    let display_name = doc
        .remote
        .as_deref()
        .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
    let bare = display_name
        .split_once(':')
        .map_or(display_name, |(_, rest)| rest);
    let bare = bare
        .rsplit_once('<')
        .filter(|(_, suffix)| suffix.ends_with('>') && suffix.len() > 1)
        .map_or(bare, |(prefix, _)| prefix);
    bare.eq_ignore_ascii_case("*dired-sidebar*")
}

impl Editor {
    pub(in crate::editor) fn pane(&self, id: usize) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    /// Mark a newly-split pane's cloned initial buffer as a transient seed so
    /// replacing it with the command's target buffer does not push the seed
    /// onto the pane's history.
    pub(in crate::editor) fn mark_pane_ephemeral(&mut self, id: usize) {
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) {
            pane.ephemeral_initial = true;
        }
    }

    /// Clear `ephemeral_initial` on pane `id` after a synchronous switch that
    /// may have been a no-op because the pane already showed the target buffer.
    pub(in crate::editor) fn clear_pane_ephemeral(&mut self, id: usize) {
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) {
            pane.ephemeral_initial = false;
        }
    }

    /// Whether `name` is an interactive command that creates a new terminal.
    pub(in crate::editor) fn is_new_term_command(name: &str) -> bool {
        matches!(name.trim(), "term" | "ansi-term" | "multiplexer-term")
    }

    /// Whether the selected pane currently holds a disposable empty placeholder
    /// buffer (such as the blank `[No Name]` created by a fresh workspace tab,
    /// or the `*welcome*` splash when it is the sole window) that should be
    /// reused in place rather than kept beside a new right-hand split.
    fn is_reusable_empty_pane(&self) -> bool {
        let doc = &self.active;
        if self.panes.len() == 1 && doc.name == "*welcome*" {
            return true;
        }
        doc.path.is_none()
            && doc.special.is_none()
            && doc.remote.is_none()
            && !doc.modified
            && doc.buffer.len() == 0
            && (doc.name == "[No Name]" || doc.name.starts_with("[No Name]<"))
    }

    /// Split the selected pane horizontally (new panel to the right), mark its
    /// cloned buffer ephemeral so it doesn't pollute history, and focus the new
    /// right-hand pane — unless the current pane is a reusable empty placeholder.
    pub(in crate::editor) fn split_right_for_minibuffer_open(&mut self, cx: &mut Context<Self>) {
        if self.is_reusable_empty_pane() {
            return;
        }
        let new_id = self.next_pane_id;
        self.split_window(SplitAxis::Horizontal, cx);
        self.mark_pane_ephemeral(new_id);
        self.select_pane(new_id, cx);
    }

    /// Prepare the target pane before opening or creating a file from the
    /// minibuffer or Helm:
    /// - If a pane in the current workspace already displays that file, focus
    ///   that pane rather than duplicating it.
    /// - If `input` resolves to a directory, leave panes unchanged.
    /// - Otherwise split to the right (reusing an empty placeholder pane if
    ///   active) so the file opens in a new panel on the right by default.
    pub(in crate::editor) fn prepare_right_split_for_file(
        &mut self,
        input: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = std::path::PathBuf::from(expand_path(trimmed));
        if path.as_os_str().is_empty() {
            return;
        }
        let path = crate::remote::canonical(&path).unwrap_or(path);
        if path.is_dir() {
            return;
        }
        let identity = super::buffers::file_identity(&path);
        let existing_doc = self.docs().find(|d| {
            d.path
                .as_deref()
                .is_some_and(|p| super::buffers::file_identity(p) == identity)
        });
        if let Some(doc) = existing_doc {
            if let Some(pane_id) = self
                .panes
                .iter()
                .find(|p| p.buffer == doc.name)
                .map(|p| p.id)
            {
                self.select_pane(pane_id, cx);
                return;
            }
            // Already open in another tab group: don't split the current group —
            // let `find_file` -> `switch_to_visiting` shift to that tab group.
            if self.find_buffer_in_other_tab_group(&doc.name).is_some() {
                return;
            }
        }
        self.split_right_for_minibuffer_open(cx);
    }

    /// Update every pane's current buffer and history after a buffer rename
    /// (across both the active workspace and all inactive workspace tabs).
    pub(in crate::editor) fn rename_pane_buffers(&mut self, old: &str, new: &str) {
        for pane in &mut self.panes {
            pane.rename_buffer(old, new);
        }
        for (idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if idx != self.active_workspace_idx {
                for pane in &mut ws.panes {
                    pane.rename_buffer(old, new);
                }
            }
        }
    }

    /// Remove a killed buffer from every pane's recent-buffer history (and
    /// repair any inactive workspace pane that was displaying the killed buffer).
    pub(in crate::editor) fn forget_pane_history(&mut self, name: &str) {
        for pane in &mut self.panes {
            pane.forget_history(name);
        }
        let local_fallback = if self.active.name != name && self.active.remote.is_none() {
            self.active.name.clone()
        } else {
            self.inactive
                .iter()
                .rev()
                .find(|d| d.name != name && d.remote.is_none())
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "*scratch*".to_string())
        };
        for idx in 0..self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                continue;
            }
            for pane in &mut self.workspace_tabs[idx].panes {
                pane.forget_history(name);
            }
            let ws_host = self.workspace_tabs[idx]
                .host
                .remote_alias()
                .map(str::to_string);
            let mut repairs: Vec<(usize, String)> = Vec::new();
            for pane in &self.workspace_tabs[idx].panes {
                if pane.buffer == name {
                    let replacement = pane
                        .history
                        .iter()
                        .rev()
                        .find(|h| {
                            h.as_str() != name
                                && self.doc_by_name(h).is_some_and(|d| {
                                    d.remote.as_deref().map(|r| r.host_alias.as_str())
                                        == ws_host.as_deref()
                                })
                        })
                        .cloned()
                        .or_else(|| {
                            if ws_host.is_none() {
                                Some(local_fallback.clone())
                            } else {
                                self.docs()
                                    .find(|d| {
                                        d.name != name
                                            && d.remote.as_deref().map(|r| r.host_alias.as_str())
                                                == ws_host.as_deref()
                                    })
                                    .map(|d| d.name.clone())
                            }
                        });
                    if let Some(replacement) = replacement {
                        repairs.push((pane.id, replacement));
                    }
                }
            }
            for (pane_id, replacement) in repairs {
                if let Some(pane) = self.workspace_tabs[idx]
                    .panes
                    .iter_mut()
                    .find(|p| p.id == pane_id)
                {
                    pane.buffer = replacement;
                    pane.point = 0;
                    pane.scroll = px(0.);
                }
            }
        }
    }

    /// ID of the currently active workspace tab group, if any.
    pub(crate) fn active_tab_group_id(&self) -> Option<u64> {
        self.workspace_tabs
            .get(self.active_workspace_idx)
            .map(|w| w.id)
    }

    /// Whether the currently active workspace tab belongs to the local host.
    pub(crate) fn active_workspace_is_local(&self) -> bool {
        self.active_workspace_host().is_local()
    }

    /// Host domain of the currently active workspace tab.
    pub(in crate::editor) fn active_workspace_host(&self) -> &WorkspaceHost {
        self.workspace_tabs
            .get(self.active_workspace_idx)
            .map_or(&WorkspaceHost::Local, |w| &w.host)
    }

    /// `(host_alias, remote_group_id)` if the currently active workspace tab
    /// mirrors a remote multiplexer host's structured tab group.
    pub(in crate::editor) fn active_remote_tab_group(&self) -> Option<(&str, u64)> {
        self.active_workspace_host().remote_tab_group()
    }

    /// Preferred local ([`WorkspaceHost::Local`]) workspace tab id to restore
    /// when switching back from a remote multiplexer host.
    pub(in crate::editor) fn preferred_local_workspace_id(&self) -> Option<u64> {
        if let Some(id) = self.last_local_workspace_id
            && self
                .workspace_tabs
                .iter()
                .any(|w| w.id == id && w.host.is_local())
        {
            return Some(id);
        }
        self.workspace_tabs
            .iter()
            .find(|w| w.host.is_local())
            .map(|w| w.id)
    }

    /// Workspace tab IDs belonging to the same host domain (local vs a given
    /// remote host alias) as the currently active workspace tab.
    pub(in crate::editor) fn same_host_workspace_tab_ids(&self) -> Vec<u64> {
        let cur_host = self.active_workspace_host().remote_alias();
        self.workspace_tabs
            .iter()
            .filter(|w| w.host.remote_alias() == cur_host)
            .map(|w| w.id)
            .collect()
    }

    /// Count of local ([`WorkspaceHost::Local`]) workspace tabs.
    pub(in crate::editor) fn local_workspace_tab_count(&self) -> usize {
        self.workspace_tabs
            .iter()
            .filter(|w| w.host.is_local())
            .count()
    }

    /// True when the editor has exactly one local workspace tab and that tab
    /// currently displays a single pane (the mode where [`Self::titlebar_tabs`]
    /// renders every open Primary local buffer as its own tab).
    pub(in crate::editor) fn is_single_pane_single_local_ws(&self) -> bool {
        let mut local_idx: Option<usize> = None;
        for (idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws.host.is_local() {
                if local_idx.is_some() {
                    return false;
                }
                local_idx = Some(idx);
            }
        }
        let Some(idx) = local_idx else {
            return false;
        };
        let pane_count = if idx == self.active_workspace_idx {
            self.panes.len()
        } else {
            self.workspace_tabs[idx].panes.len()
        };
        pane_count == 1
    }

    /// When leaving single-workspace, single-pane mode (e.g. creating a second
    /// tab group or splitting from a multiplexer client), promote any unattached
    /// `Primary` local buffers that were visible as tabs into their own
    /// single-pane local [`WorkspaceTab`]s in stable document-ID order so no
    /// existing tab disappears from the title bar.
    pub(in crate::editor) fn promote_single_workspace_primary_buffers_to_tab_groups(
        &mut self,
        exclude_buf_id: Option<crate::multiplexer::BufferId>,
    ) {
        if !self.is_single_pane_single_local_ws() {
            return;
        }
        let Some(mut local_ws_idx) = self.workspace_tabs.iter().position(|w| w.host.is_local())
        else {
            return;
        };
        let sole_buf_name = if local_ws_idx == self.active_workspace_idx {
            self.panes.first().map(|p| p.buffer.clone())
        } else {
            self.workspace_tabs[local_ws_idx]
                .panes
                .first()
                .map(|p| p.buffer.clone())
        };
        let sole_doc_id = sole_buf_name.as_deref().and_then(|name| {
            self.doc_by_name(name)
                .filter(|d| {
                    d.remote.is_none()
                        && titlebar_menu::doc_tab_tier(d) == titlebar_menu::BufferTabTier::Primary
                })
                .map(|d| d.id)
        });

        let mut unattached: Vec<(crate::multiplexer::BufferId, String, usize, Pixels)> = self
            .docs()
            .filter(|d| {
                d.remote.is_none()
                    && titlebar_menu::doc_tab_tier(d) == titlebar_menu::BufferTabTier::Primary
                    && sole_buf_name.as_deref() != Some(d.name.as_str())
                    && exclude_buf_id != Some(d.id)
            })
            .map(|d| (d.id, d.name.clone(), d.selected_range.end, d.scroll_offset))
            .collect();
        if unattached.is_empty() {
            return;
        }
        unattached.sort_by_key(|(id, _, _, _)| *id);

        let mut before = Vec::new();
        let mut after = Vec::new();
        for item in unattached {
            if sole_doc_id.is_none_or(|sid| item.0 < sid) {
                before.push(item);
            } else {
                after.push(item);
            }
        }

        for (_, name, point, scroll) in before {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.insert(
                local_ws_idx,
                WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![Pane::new(0, name, point, scroll)],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: false,
                },
            );
            if local_ws_idx <= self.active_workspace_idx {
                self.active_workspace_idx += 1;
            }
            local_ws_idx += 1;
        }

        for (insert_after, (_, name, point, scroll)) in (local_ws_idx + 1..).zip(after) {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.insert(
                insert_after,
                WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![Pane::new(0, name, point, scroll)],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: false,
                },
            );
            if insert_after <= self.active_workspace_idx {
                self.active_workspace_idx += 1;
            }
        }
    }

    /// Attach a local buffer into its own background local [`WorkspaceTab`] if
    /// it is not already displayed in any local workspace tab, without stealing
    /// the host user's active tab group.
    pub(in crate::editor) fn attach_inactive_buffer_to_new_local_tab_group(
        &mut self,
        buf_name: String,
        show_non_primary: bool,
    ) -> Option<u64> {
        let already_shown = self.workspace_tabs.iter().enumerate().any(|(idx, ws)| {
            if ws.host.is_remote() {
                return false;
            }
            let panes = if idx == self.active_workspace_idx {
                self.panes.as_slice()
            } else {
                ws.panes.as_slice()
            };
            panes.iter().any(|p| p.buffer == buf_name)
        });
        if already_shown {
            return None;
        }
        let (point, scroll) = self
            .doc_by_name(&buf_name)
            .map(|d| (d.selected_range.end, d.scroll_offset))
            .unwrap_or((0, px(0.)));
        let ws_id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id: ws_id,
            host: WorkspaceHost::Local,
            panes: vec![Pane::new(0, buf_name, point, scroll)],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary,
        });
        Some(ws_id)
    }

    /// Return from any remote workspace tab to the preferred local workspace
    /// tab (creating a fresh local workspace tab if none exists).
    pub(in crate::editor) fn ensure_local_workspace(&mut self, cx: &mut Context<Self>) {
        if self.active_workspace_host().is_local() {
            return;
        }
        if let Some(local_ws_id) = self.preferred_local_workspace_id() {
            self.switch_workspace_tab(local_ws_id, cx);
            return;
        }
        let local_seed = self
            .inactive
            .iter()
            .rev()
            .find(|d| d.remote.is_none())
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "*scratch*".to_string());
        let id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id,
            host: WorkspaceHost::Local,
            panes: vec![Pane::new(0, local_seed, 0, px(0.))],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary: false,
        });
        let target_idx = self.workspace_tabs.len() - 1;
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane(cx);
        // Deliberately switching workspace tabs should let `buffer-select-hook`
        // (e.g. `perspective-follow`) track the target tab group's project
        // without altering the tab group's `show_non_primary` visibility flag.
        self.run_hook("buffer-select-hook");
        self.sync_tab_groups();
        cx.notify();
    }

    /// Switch into (or create) the dedicated ad-hoc remote workspace tab
    /// ([`WorkspaceHost::RemoteHost`]) for `alias` and display `target_buf` in
    /// it, preserving all local workspace tabs and any mirrored structured
    /// remote tab groups intact.
    pub(in crate::editor) fn switch_to_remote_host_workspace(
        &mut self,
        alias: &str,
        target_buf: &str,
        cx: &mut Context<Self>,
    ) {
        let existing_idx = self
            .workspace_tabs
            .iter()
            .position(|w| matches!(&w.host, WorkspaceHost::RemoteHost(a) if a == alias));
        if let Some(idx) = existing_idx {
            if idx != self.active_workspace_idx {
                self.swap_workspace_tab_state(idx);
            }
            if let Some(pane_id) = self.pane_showing_buffer(target_buf) {
                if pane_id != self.selected_pane {
                    self.save_selected_pane();
                    self.last_pane = Some(self.selected_pane);
                    self.selected_pane = pane_id;
                    if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                        self.clear_zoom();
                    }
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
            } else {
                // Ensure the selected pane points to a valid buffer for `alias`
                // before switching to `target_buf`.
                self.switch_to_buffer_in_current_pane(target_buf, true, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }
        let ws_id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id: ws_id,
            host: WorkspaceHost::RemoteHost(alias.to_string()),
            panes: vec![Pane::new(0, target_buf.to_string(), 0, px(0.))],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary: false,
        });
        let target_idx = self.workspace_tabs.len() - 1;
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane_ex(true, cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Run `f` inside `target_tab_group_id` without switching the user's active
    /// tab group or stealing terminal focus when targeting a background tab
    /// group. When `target_tab_group_id` is `None` or already active, runs `f`
    /// directly in place.
    pub(in crate::editor) fn with_target_tab_group<T>(
        &mut self,
        target_tab_group_id: Option<u64>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>) -> Result<T, String>,
    ) -> Result<T, String> {
        let Some(target_id) = target_tab_group_id else {
            return f(self, cx);
        };
        let Some(target_idx) = self.workspace_tabs.iter().position(|w| w.id == target_id) else {
            return Err(format!("no tab group #{target_id}"));
        };
        if target_idx == self.active_workspace_idx {
            return f(self, cx);
        }

        let orig_id = self.workspace_tabs[self.active_workspace_idx].id;
        let orig_selected_range = self.active.selected_range.clone();
        let orig_selection_reversed = self.active.selection_reversed;
        let orig_scroll = self.active.scroll_offset;
        let saved_window_active = std::mem::replace(&mut self.blink.window_active, false);
        let saved_last_focused_terminal = self.last_focused_terminal.take();
        let saved_suppress = std::mem::replace(&mut self.suppress_tab_group_shift, true);
        let saved_pane_bounds = std::mem::take(&mut self.pane_bounds);
        let saved_pane_drag = self.pane_drag.take();
        let saved_hovered_pane_title = self.hovered_pane_title.take();
        let saved_hovered_pane_header = self.hovered_pane_header.take();
        let saved_extra_cursors = std::mem::take(&mut self.extra_cursors);
        let saved_snippet_fields = std::mem::take(&mut self.snippet_fields);
        let saved_avy_hints = std::mem::take(&mut self.avy_hints);
        let saved_last_yank = self.last_yank.take();
        let saved_last_was_yank = self.last_was_yank;
        let saved_sub_confirm = self.vim.sub_confirm.take();
        let saved_completion_popup = self.completion_popup.take();
        let saved_completion_popup_hit = self.completion_popup_hit.take();
        let saved_completion_range = self.completion_range.take();
        let saved_completion_auto_pending = self.completion_auto_pending;
        let saved_render_redirect = self.render_redirect.take();

        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane_ex(false, cx);

        let result = f(self, cx);

        if let Some(orig_idx) = self.workspace_tabs.iter().position(|w| w.id == orig_id) {
            self.swap_workspace_tab_state(orig_idx);
            self.sync_active_buffer_to_selected_pane_ex(false, cx);
            let start =
                crate::script::snap_byte(self.active.buffer.rope(), orig_selected_range.start);
            let end = crate::script::snap_byte(self.active.buffer.rope(), orig_selected_range.end)
                .max(start);
            self.active.selected_range = start..end;
            self.active.selection_reversed = orig_selection_reversed;
            self.active.scroll_offset = orig_scroll;
        }

        self.pane_bounds = saved_pane_bounds;
        self.pane_drag = saved_pane_drag;
        self.hovered_pane_title = saved_hovered_pane_title;
        self.hovered_pane_header = saved_hovered_pane_header;
        self.extra_cursors = saved_extra_cursors;
        self.snippet_fields = saved_snippet_fields;
        self.avy_hints = saved_avy_hints;
        self.last_yank = saved_last_yank;
        self.last_was_yank = saved_last_was_yank;
        self.vim.sub_confirm = saved_sub_confirm;
        self.completion_popup = saved_completion_popup;
        self.completion_popup_hit = saved_completion_popup_hit;
        self.completion_range = saved_completion_range;
        self.completion_auto_pending = saved_completion_auto_pending;
        self.render_redirect = saved_render_redirect;
        self.suppress_tab_group_shift = saved_suppress;
        self.blink.window_active = saved_window_active;
        self.last_focused_terminal = saved_last_focused_terminal;
        self.sync_buffers();
        self.sync_tab_groups();
        cx.notify();
        result
    }

    /// If any non-sidebar pane in the active tab group already displays a buffer
    /// visiting `identity`, return that pane's ID (preferring `selected_pane`
    /// when `!exclude_selected`).
    pub(in crate::editor) fn pane_visiting_in_current_tab_group(
        &self,
        identity: &std::path::Path,
        exclude_selected: bool,
    ) -> Option<usize> {
        let visits_non_sidebar = |pane: &Pane| -> bool {
            self.doc_by_name(&pane.buffer).is_some_and(|doc| {
                !is_dired_file_tree_doc(doc)
                    && doc
                        .path
                        .as_deref()
                        .is_some_and(|p| super::buffers::file_identity(p) == identity)
            })
        };
        if !exclude_selected
            && let Some(sel) = self.pane(self.selected_pane)
            && visits_non_sidebar(sel)
        {
            return Some(sel.id);
        }
        self.layout.leaves().into_iter().find(|&id| {
            (!exclude_selected || id != self.selected_pane)
                && self.pane(id).is_some_and(visits_non_sidebar)
        })
    }

    /// Run `f` with `pane_id` selected inside `tab_group_id` (without switching
    /// the active tab group if `tab_group_id` is currently inactive, and without
    /// letting the callback shift to another tab group). Used by async file-open
    /// callbacks initiated for a specific tab group/pane.
    pub(in crate::editor) fn with_target_tab_group_and_pane(
        &mut self,
        tab_group_id: u64,
        pane_id: usize,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let _ = self.with_target_tab_group(Some(tab_group_id), cx, |editor, cx| {
            let saved_suppress = std::mem::replace(&mut editor.suppress_tab_group_shift, true);
            if editor.layout.contains(pane_id) && editor.pane(pane_id).is_some() {
                editor.select_pane(pane_id, cx);
            }
            f(editor, cx);
            editor.suppress_tab_group_shift = saved_suppress;
            Ok(())
        });
    }

    /// Snapshot live pane/layout state into the active workspace tab slot and
    /// load `target_idx`'s layout as the live view.
    pub(in crate::editor) fn swap_workspace_tab_state(&mut self, target_idx: usize) {
        if target_idx == self.active_workspace_idx || target_idx >= self.workspace_tabs.len() {
            return;
        }
        self.save_selected_pane();
        let cur = self.active_workspace_idx;
        if self.workspace_tabs[cur].host.is_local() {
            self.last_local_workspace_id = Some(self.workspace_tabs[cur].id);
        }
        let saved_panes = std::mem::take(&mut self.panes);
        let saved_layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(0));
        let saved_selected = self.selected_pane;
        let saved_zoomed = self.zoomed_pane;
        let saved_last = self.last_pane;
        let saved_next = self.next_pane_id;
        let saved_winner = std::mem::take(&mut self.winner);
        self.workspace_tabs[cur].panes = saved_panes;
        self.workspace_tabs[cur].layout = saved_layout;
        self.workspace_tabs[cur].selected_pane = saved_selected;
        self.workspace_tabs[cur].zoomed_pane = saved_zoomed;
        self.workspace_tabs[cur].last_pane = saved_last;
        self.workspace_tabs[cur].next_pane_id = saved_next;
        self.workspace_tabs[cur].winner = saved_winner;

        self.panes = std::mem::take(&mut self.workspace_tabs[target_idx].panes);
        self.layout = std::mem::replace(
            &mut self.workspace_tabs[target_idx].layout,
            WindowLayout::Leaf(0),
        );
        self.selected_pane = self.workspace_tabs[target_idx].selected_pane;
        self.zoomed_pane = self.workspace_tabs[target_idx].zoomed_pane;
        self.last_pane = self.workspace_tabs[target_idx].last_pane;
        self.next_pane_id = self.workspace_tabs[target_idx].next_pane_id;
        self.winner = std::mem::take(&mut self.workspace_tabs[target_idx].winner);
        self.active_workspace_idx = target_idx;
        if self.workspace_tabs[target_idx].host.is_local() {
            self.last_local_workspace_id = Some(self.workspace_tabs[target_idx].id);
        }
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;
    }

    /// Find the first pane displaying `name` in the currently active tab group,
    /// preferring the selected pane if it already shows `name`.
    pub(in crate::editor) fn pane_showing_buffer(&self, name: &str) -> Option<usize> {
        if self
            .pane(self.selected_pane)
            .is_some_and(|p| p.buffer == name)
        {
            return Some(self.selected_pane);
        }
        self.panes.iter().find(|p| p.buffer == name).map(|p| p.id)
    }

    /// If `name` is NOT displayed in the currently focused tab group (of its
    /// own host domain), search other workspace tab groups belonging to the
    /// same host domain for a pane displaying `name`, returning
    /// `(workspace_idx, pane_id)` (preferring structured remote tab groups over
    /// ad-hoc remote host tabs, and preferring that tab group's selected pane).
    pub(in crate::editor) fn find_buffer_in_other_tab_group(
        &self,
        name: &str,
    ) -> Option<(usize, usize)> {
        let target_host = self
            .doc_by_name(name)
            .and_then(|d| d.remote.as_deref())
            .map(|r| r.host_alias.as_str());
        if self.workspace_tabs.len() <= 1
            || (self.active_workspace_host().remote_alias() == target_host
                && self.panes.iter().any(|p| p.buffer == name))
        {
            return None;
        }
        let mut fallback_remote_host: Option<(usize, usize)> = None;
        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws_idx == self.active_workspace_idx || ws.host.remote_alias() != target_host {
                continue;
            }
            let hit = if ws
                .panes
                .iter()
                .any(|p| p.id == ws.selected_pane && p.buffer == name)
            {
                Some((ws_idx, ws.selected_pane))
            } else {
                ws.panes
                    .iter()
                    .find(|p| p.buffer == name)
                    .map(|pane| (ws_idx, pane.id))
            };
            if let Some(hit) = hit {
                if matches!(ws.host, WorkspaceHost::RemoteHost(_)) {
                    if fallback_remote_host.is_none() {
                        fallback_remote_host = Some(hit);
                    }
                } else {
                    return Some(hit);
                }
            }
        }
        fallback_remote_host
    }

    /// Whether `name` is displayed in any pane other than `exclude_pane_id` in
    /// the active tab group, or in any pane of another workspace tab group.
    pub(in crate::editor) fn buffer_in_any_other_pane(
        &self,
        exclude_pane_id: Option<usize>,
        name: &str,
    ) -> bool {
        if self
            .panes
            .iter()
            .any(|p| Some(p.id) != exclude_pane_id && p.buffer == name)
        {
            return true;
        }
        self.workspace_tabs.iter().enumerate().any(|(idx, ws)| {
            idx != self.active_workspace_idx && ws.panes.iter().any(|p| p.buffer == name)
        })
    }

    /// If `name` is currently displayed in another workspace tab group (and not
    /// in the focused tab group), shift to that tab group and focus the pane
    /// showing `name`. Returns `true` when a tab-group shift occurred.
    pub(in crate::editor) fn switch_to_other_tab_group_for_buffer(
        &mut self,
        name: &str,
        deliberate: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((ws_idx, pane_id)) = self.find_buffer_in_other_tab_group(name) else {
            return false;
        };
        self.swap_workspace_tab_state(ws_idx);
        self.selected_pane = pane_id;
        if self.zoomed_pane.is_some_and(|z| z != pane_id) {
            self.clear_zoom();
        }
        self.sync_active_buffer_to_selected_pane_ex(deliberate, cx);
        self.sync_tab_groups();
        cx.notify();
        true
    }

    /// Switch to workspace tab group `tab_group_id` (if different from the
    /// currently focused group) and focus/activate buffer `name` within it.
    pub(crate) fn switch_to_buffer_in_tab_group(
        &mut self,
        tab_group_id: u64,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim();
        if !self.has_buffer(name) {
            self.echo(format!("No buffer named {name}"), cx);
            return;
        }
        let Some(target_idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.id == tab_group_id)
        else {
            self.switch_to_buffer(name, cx);
            return;
        };
        if target_idx != self.active_workspace_idx {
            self.swap_workspace_tab_state(target_idx);
            if let Some(pane_id) = self.pane_showing_buffer(name) {
                self.selected_pane = pane_id;
                if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                    self.clear_zoom();
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
                self.sync_tab_groups();
                cx.notify();
                return;
            }
            self.sync_active_buffer_to_selected_pane_ex(false, cx);
            self.switch_to_buffer_in_current_pane(name, true, cx);
            return;
        }
        // Target tab group is already focused: if `name` is visible in another
        // pane of this tab group, focus that pane instead of duplicating it.
        if let Some(pane_id) = self.pane_showing_buffer(name) {
            if pane_id != self.selected_pane {
                self.save_selected_pane();
                self.last_pane = Some(self.selected_pane);
                self.selected_pane = pane_id;
                if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                    self.clear_zoom();
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
                self.sync_tab_groups();
            }
            cx.notify();
            return;
        }
        self.switch_to_buffer_in_current_pane(name, true, cx);
    }

    /// Focus `name` in response to clicking an OS completion notification,
    /// returning `true` if this editor owns that buffer.
    pub fn focus_notification_buffer(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        if !self.has_buffer(name) {
            return false;
        }
        if name != self.active.name {
            if let Some(pane_id) = self.pane_showing_buffer(name) {
                if pane_id != self.selected_pane {
                    self.save_selected_pane();
                    self.last_pane = Some(self.selected_pane);
                    self.selected_pane = pane_id;
                    if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                        self.clear_zoom();
                    }
                    self.sync_active_buffer_to_selected_pane_ex(true, cx);
                    self.sync_tab_groups();
                }
            } else {
                self.switch_to_buffer(name, cx);
            }
        }
        self.active.has_unread_completion = false;
        self.active.banner_sent_since_focus = false;
        if let Some(tid) = self.active_terminal_id()
            && let Some(t) = self.terminals.get_mut(&tid)
        {
            t.reset_wire_notification_latch();
        }
        crate::notify::dismiss_completion_banner(cx, name);
        cx.notify();
        true
    }

    /// Restore `self.active` to match the currently selected pane's buffer,
    /// point, and scroll after switching workspace tabs.
    pub(in crate::editor) fn sync_active_buffer_to_selected_pane(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.sync_active_buffer_to_selected_pane_ex(false, cx);
    }

    fn sync_active_buffer_to_selected_pane_ex(&mut self, deliberate: bool, cx: &mut Context<Self>) {
        let target_buffer = self
            .pane(self.selected_pane)
            .map(|p| p.buffer.clone())
            .unwrap_or_default();
        let restore = self.pane(self.selected_pane).map(|p| (p.point, p.scroll));
        if !target_buffer.is_empty() && target_buffer != self.active.name {
            if self.has_buffer(&target_buffer) {
                self.switch_to_buffer_in_current_pane(&target_buffer, deliberate, cx);
            } else {
                let fallback = self.active.name.clone();
                let selected = self.selected_pane;
                if let Some(pane) = self.panes.iter_mut().find(|p| p.id == selected) {
                    pane.buffer = fallback;
                }
            }
        }
        if let Some((point, scroll)) = restore {
            let point = crate::script::snap_byte(self.active.buffer.rope(), point);
            self.move_to(point, cx);
            self.active.scroll_offset = scroll;
        }
    }

    /// Prepare a fresh workspace tab (or reuse the active workspace tab in
    /// place when it holds only non-primary special buffers) with pane 0 marked
    /// ephemeral and ready to receive a new buffer.
    pub(in crate::editor) fn prepare_new_workspace_tab(&mut self) {
        self.context_menu = None;
        self.buffer_switcher_fold_menu();
        let active_is_remote = self.active_workspace_host().is_remote();
        let active_show_non_primary =
            self.workspace_tabs[self.active_workspace_idx].show_non_primary;
        let active_ws_has_visible_tab = self.panes.iter().any(|p| {
            let doc = self.doc_by_name(&p.buffer).unwrap_or(&self.active);
            let tier = titlebar_menu::doc_tab_tier(doc);
            tier == titlebar_menu::BufferTabTier::Primary
                || (active_show_non_primary && tier != titlebar_menu::BufferTabTier::Placeholder)
        });
        let seed_buffer = if active_is_remote {
            self.inactive
                .iter()
                .rev()
                .find(|d| d.remote.is_none())
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "*scratch*".to_string())
        } else {
            self.active.name.clone()
        };
        if active_ws_has_visible_tab || active_is_remote {
            self.promote_single_workspace_primary_buffers_to_tab_groups(None);
            self.save_selected_pane();
            let cur = self.active_workspace_idx;
            if self.workspace_tabs[cur].host.is_local() {
                self.last_local_workspace_id = Some(self.workspace_tabs[cur].id);
            }
            self.workspace_tabs[cur].panes = std::mem::take(&mut self.panes);
            self.workspace_tabs[cur].layout =
                std::mem::replace(&mut self.layout, WindowLayout::Leaf(0));
            self.workspace_tabs[cur].selected_pane = self.selected_pane;
            self.workspace_tabs[cur].zoomed_pane = self.zoomed_pane;
            self.workspace_tabs[cur].last_pane = self.last_pane;
            self.workspace_tabs[cur].next_pane_id = self.next_pane_id;
            self.workspace_tabs[cur].winner = std::mem::take(&mut self.winner);

            let id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.push(WorkspaceTab {
                id,
                host: WorkspaceHost::Local,
                panes: Vec::new(),
                layout: WindowLayout::Leaf(0),
                selected_pane: 0,
                zoomed_pane: None,
                last_pane: None,
                next_pane_id: 1,
                winner: winner::Winner::default(),
                show_non_primary: false,
            });
            self.active_workspace_idx = self.workspace_tabs.len() - 1;
            self.last_local_workspace_id = Some(id);
        } else {
            self.workspace_tabs[self.active_workspace_idx].show_non_primary = false;
            self.winner = winner::Winner::default();
        }
        self.panes = vec![Pane::new(0, seed_buffer, 0, px(0.))];
        self.mark_pane_ephemeral(0);
        self.layout = WindowLayout::Leaf(0);
        self.selected_pane = 0;
        self.zoomed_pane = None;
        self.last_pane = None;
        self.next_pane_id = 1;
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;
    }

    /// Create a fresh title-bar workspace tab / tab group (`+` button on the
    /// far right of the title bar), defaulting to whatever buffer is configured
    /// by the `startup-buffer` setting (`"empty"`, `"terminal"`, `"prose"`, or
    /// `"scratch"`).
    ///
    /// When the active workspace tab contains only non-primary special buffers
    /// (such as `*scratch*`, `*Messages*`, `*welcome*`, or companion buffers),
    /// reuses that workspace tab in place so special buffers are never stranded
    /// as standalone title-bar tabs.
    pub fn new_workspace_tab(&mut self, cx: &mut Context<Self>) {
        self.new_workspace_tab_in_dir(None, cx);
    }

    /// Like [`Self::new_workspace_tab`], optionally seeding a new terminal tab
    /// group in `dir` (e.g. the caller shell's working directory when `macros`
    /// is invoked externally with no file arguments) instead of `$HOME`.
    pub(crate) fn new_workspace_tab_in_dir(
        &mut self,
        dir: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        let choice = cx
            .global::<crate::settings::Settings>()
            .startup_buffer()
            .trim()
            .to_ascii_lowercase();
        let action = match choice.as_str() {
            "terminal" | "term" => NewBufferMenuAction::Terminal,
            "scratch" => NewBufferMenuAction::Scratch,
            "prose" | "writer" => NewBufferMenuAction::NewProseBuffer,
            _ => NewBufferMenuAction::NewEmptyBuffer,
        };
        self.new_workspace_tab_with_action_in_dir(action, dir, cx);
    }

    /// Create a fresh title-bar workspace tab and populate it with the buffer
    /// described by `action` (used by both `+` quick-click and the `+`
    /// hold-click new-buffer dropdown menu).
    pub(crate) fn new_workspace_tab_with_action(
        &mut self,
        action: NewBufferMenuAction,
        cx: &mut Context<Self>,
    ) {
        self.new_workspace_tab_with_action_in_dir(action, None, cx);
    }

    /// Populate `target_id` (an ephemeral placeholder pane in either a brand-new
    /// workspace tab or a freshly created split) with the buffer described by
    /// `action`. When `new_tab_dir` is `Some`, terminal launches start in that
    /// explicit directory (matching the `+` new-tab button) and Scratch marks
    /// `show_non_primary` on the active workspace tab.
    fn open_new_buffer_menu_action(
        &mut self,
        target_id: usize,
        action: NewBufferMenuAction,
        new_tab_dir: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match action {
            NewBufferMenuAction::NewEmptyBuffer => {
                self.new_empty_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::NewGridBuffer => {
                self.new_grid_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::NewProseBuffer => {
                self.new_prose_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::Scratch => {
                self.open_scratch_buffer(cx);
                self.clear_pane_ephemeral(target_id);
                if new_tab_dir.is_some() {
                    self.workspace_tabs[self.active_workspace_idx].show_non_primary = true;
                }
            }
            NewBufferMenuAction::Welcome => {
                // Show `*welcome*` immediately (creating a placeholder if not
                // yet rendered so the pane shows it with zero flicker and stays
                // reusable), then dispatch `welcome` to render/refresh.
                if self.has_buffer("*welcome*") {
                    self.switch_to_buffer_in_current_pane("*welcome*", true, cx);
                } else {
                    self.switch_to_doc(make_special_document(
                        "*welcome*".into(),
                        "welcome-mode",
                        "",
                    ));
                    self.after_activation(true, cx);
                }
                self.clear_pane_ephemeral(target_id);
                self.script.dispatch_action("welcome", None);
            }
            NewBufferMenuAction::Terminal => {
                // Keep target pane ephemeral so the dispatched terminal replaces
                // it in place.
                if let Some(start_dir) = new_tab_dir {
                    self.script
                        .dispatch_action("term-in-directory", Some(&start_dir));
                } else {
                    self.publish_point();
                    self.script.dispatch_action("term", None);
                }
            }
            NewBufferMenuAction::TermProgram(program) => {
                if let Some(start_dir) = new_tab_dir {
                    self.script
                        .dispatch_action_args("term-open-in-directory", vec![program, start_dir]);
                } else {
                    self.publish_point();
                    self.script.dispatch_action("term-open", Some(&program));
                }
            }
            NewBufferMenuAction::Command { name, arg } => {
                // Keep target pane ephemeral so whatever buffer the command
                // opens replaces it in place.
                self.publish_point();
                self.script.dispatch_action(&name, arg.as_deref());
            }
        }
    }

    fn new_workspace_tab_with_action_in_dir(
        &mut self,
        action: NewBufferMenuAction,
        dir: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        if self.multiplexer_client_new_tab_group(&action, dir) {
            self.context_menu = None;
            self.buffer_switcher_fold_menu();
            cx.notify();
            return;
        }
        self.prepare_new_workspace_tab();
        let start_dir = dir
            .filter(|p| p.is_dir())
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| crate::runtime::home_dir().map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_default();
        self.open_new_buffer_menu_action(0, action, Some(start_dir), cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Switch to the workspace tab with id `tab_id`, restoring its entire
    /// split-pane layout and focused buffer.
    pub fn switch_workspace_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.cancel_split_button_hold();
        self.buffer_switcher_fold_menu();
        let Some(target_idx) = self.workspace_tabs.iter().position(|w| w.id == tab_id) else {
            return;
        };
        if target_idx == self.active_workspace_idx {
            return;
        }
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane(cx);
        // Deliberately switching workspace tabs should let `buffer-select-hook`
        // (e.g. `perspective-follow`) track the target tab group's project
        // without altering the tab group's `show_non_primary` visibility flag.
        self.run_hook("buffer-select-hook");
        self.sync_tab_groups();
        cx.notify();
    }

    /// Cycle to the next workspace tab group (wrapping).
    pub fn next_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some((alias, group_id)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        {
            if let Some(next_id) = self.adjacent_remote_tab_group_id(&alias, group_id, 1) {
                self.multiplexer_open_remote_tab_group(&alias, next_id, None, cx);
                return;
            }
            self.echo("Only one tab group", cx);
            return;
        }
        let ids = self.same_host_workspace_tab_ids();
        if ids.len() <= 1 {
            self.echo("Only one tab group", cx);
            return;
        }
        let active_id = self.workspace_tabs[self.active_workspace_idx].id;
        let pos = ids.iter().position(|&id| id == active_id).unwrap_or(0);
        let id = ids[(pos + 1) % ids.len()];
        self.switch_workspace_tab(id, cx);
    }

    /// Cycle to the previous workspace tab group (wrapping).
    pub fn previous_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some((alias, group_id)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        {
            if let Some(prev_id) = self.adjacent_remote_tab_group_id(&alias, group_id, -1) {
                self.multiplexer_open_remote_tab_group(&alias, prev_id, None, cx);
                return;
            }
            self.echo("Only one tab group", cx);
            return;
        }
        let ids = self.same_host_workspace_tab_ids();
        let len = ids.len();
        if len <= 1 {
            self.echo("Only one tab group", cx);
            return;
        }
        let active_id = self.workspace_tabs[self.active_workspace_idx].id;
        let pos = ids.iter().position(|&id| id == active_id).unwrap_or(0);
        let id = ids[(pos + len - 1) % len];
        self.switch_workspace_tab(id, cx);
    }

    /// Close the currently focused workspace tab group.
    pub fn close_active_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspace_tabs.get(self.active_workspace_idx) {
            let id = ws.id;
            self.close_workspace_tab(id, cx);
        }
    }

    /// Switch to workspace tab `tab_id` (if not already active) and focus
    /// `pane_id` inside it (invoked when clicking a buffer row in a tab's hover
    /// popover).
    pub fn activate_workspace_pane(&mut self, tab_id: u64, pane_id: usize, cx: &mut Context<Self>) {
        self.switch_workspace_tab(tab_id, cx);
        if self.pane(pane_id).is_some() {
            self.select_pane(pane_id, cx);
        }
    }

    /// Close workspace tab `tab_id`, killing the buffers exclusive to it. When
    /// other workspace tabs exist, removes `tab_id` and switches to an adjacent
    /// one (or back to the local workspace when closing the last remote tab);
    /// when `tab_id` is the only remaining workspace tab, closes the window (or
    /// quits Macros if it's the last window) instead of dropping to `*scratch*`.
    pub fn close_workspace_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.close_workspace_tab_inner(tab_id, None, cx);
    }

    /// Continue closing workspace tab `tab_id` after the user confirmed
    /// saving or discarding `confirmed_buffer`.
    pub(in crate::editor) fn close_workspace_tab_after_confirm(
        &mut self,
        tab_id: u64,
        confirmed_buffer: &str,
        cx: &mut Context<Self>,
    ) {
        self.close_workspace_tab_inner(tab_id, Some(confirmed_buffer), cx);
    }

    fn close_workspace_tab_inner(
        &mut self,
        tab_id: u64,
        confirmed_buffer: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.buffer_switcher_fold_menu();
        let Some(idx) = self.workspace_tabs.iter().position(|w| w.id == tab_id) else {
            return;
        };
        let closing_host = self.workspace_tabs[idx]
            .host
            .remote_alias()
            .map(str::to_string);
        let same_host_indices: Vec<usize> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.host.remote_alias() == closing_host.as_deref())
            .map(|(i, _)| i)
            .collect();
        let neighbor_idx = if same_host_indices.len() > 1 {
            let pos = same_host_indices
                .iter()
                .position(|&i| i == idx)
                .unwrap_or(0);
            Some(if pos > 0 {
                same_host_indices[pos - 1]
            } else {
                same_host_indices[1]
            })
        } else if closing_host.is_some()
            && let Some(local_ws_id) = self.preferred_local_workspace_id()
            && let Some(local_idx) = self
                .workspace_tabs
                .iter()
                .position(|w| w.id == local_ws_id && w.id != tab_id)
        {
            Some(local_idx)
        } else if self.workspace_tabs.len() > 1 {
            Some(if idx > 0 { idx - 1 } else { 1 })
        } else {
            None
        };
        let Some(neighbor) = neighbor_idx else {
            self.close_window_or_quit(cx);
            return;
        };
        // Gather buffers displayed in the closing workspace that are not shown
        // in any other workspace tab.
        let closing_buffers: Vec<String> = {
            let panes = if idx == self.active_workspace_idx {
                &self.panes
            } else {
                &self.workspace_tabs[idx].panes
            };
            let mut names = Vec::new();
            for p in panes {
                if !names.contains(&p.buffer) {
                    names.push(p.buffer.clone());
                }
            }
            names
        };
        let other_buffers: std::collections::HashSet<String> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != idx)
            .flat_map(|(i, ws)| {
                let panes = if i == self.active_workspace_idx {
                    &self.panes
                } else {
                    &ws.panes
                };
                panes.iter().map(|p| p.buffer.clone())
            })
            .collect();
        let exclusive: Vec<String> = closing_buffers
            .into_iter()
            .filter(|b| !other_buffers.contains(b))
            .collect();

        // Guard any unsaved file/grid buffer before dropping the workspace tab.
        for name in &exclusive {
            if confirmed_buffer == Some(name.as_str()) {
                continue;
            }
            if self.doc(name).is_some_and(buffers::doc_needs_kill_confirm) {
                self.switch_workspace_tab(tab_id, cx);
                if let Some(confirmed) = confirmed_buffer {
                    if let Some(pane_id) = self.pane_showing_buffer(confirmed)
                        && self.layout.leaves().len() >= 2
                    {
                        self.close_pane_if_not_sole(pane_id, cx);
                    }
                    if self.has_buffer(confirmed) && confirmed != self.active.name {
                        self.kill_buffer_named(confirmed, cx);
                    }
                }
                if let Some(pane_id) = self.pane_showing_buffer(name) {
                    self.select_pane(pane_id, cx);
                }
                self.open_confirm(
                    &format!("Buffer {name} modified; kill anyway?"),
                    PendingAction::CloseWorkspaceTabBuffer {
                        name: name.clone(),
                        tab_id,
                    },
                    cx,
                );
                return;
            }
        }

        if idx == self.active_workspace_idx {
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
        }
        self.workspace_tabs.remove(idx);
        if idx < self.active_workspace_idx {
            self.active_workspace_idx -= 1;
        }
        for name in exclusive {
            if !matches!(name.as_str(), "*scratch*" | "*Messages*") && self.has_buffer(&name) {
                self.kill_buffer_named(&name, cx);
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Close the active buffer after any unsaved-changes confirmation has
    /// already passed, cascading so a pane or tab never falls back to internal
    /// special buffers (`*scratch*`, `*Messages*`, `*welcome*`):
    ///
    /// 1. If this pane has another live real (`Primary`) buffer in its history
    ///    (and is not the dired sidebar), kill the active buffer and reveal
    ///    that previous real buffer in place.
    /// 2. Else if this tab group has multiple split panes, collapse this pane
    ///    and kill the buffer (continuing the cascade if the surviving pane was
    ///    a clone of the killed buffer).
    /// 3. Else (sole pane in this tab group):
    ///    - If another tab group exists on the same host, close this tab group
    ///      and switch to an adjacent tab group (sparing `*scratch*` /
    ///      `*Messages*`).
    ///    - Else if this is a remote tab group and a local tab group exists,
    ///      drop the remote tab group and return cleanly to local.
    ///    - Else if an unattached real (`Primary`) buffer exists on the active
    ///      host, kill the active buffer and reveal that real buffer.
    ///    - Else if another workspace tab group exists on another host, close
    ///      this tab group and switch to it.
    ///    - Else (no other panes, tab groups, or real buffers), kill the active
    ///      buffer and close this window / quit Macros.
    pub(in crate::editor) fn close_active_buffer_cascade(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.selected_pane;
        let has_pane_prev =
            !is_dired_file_tree_doc(&self.active) && self.pane_previous_buffer(pane_id).is_some();
        if has_pane_prev {
            self.kill_active_buffer(cx);
            return;
        }
        if self.layout.leaves().len() >= 2 {
            let killed = self.active.name.clone();
            self.close_pane_if_not_sole(pane_id, cx);
            if self.active.name == killed {
                self.close_active_buffer_cascade(cx);
                return;
            }
            self.close_empty_panes_showing_buffer(&killed);
            if !matches!(killed.as_str(), "*scratch*" | "*Messages*") && self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }

        let cur_host = self
            .active_workspace_host()
            .remote_alias()
            .map(str::to_string);
        let same_host_indices: Vec<usize> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.host.remote_alias() == cur_host.as_deref())
            .map(|(i, _)| i)
            .collect();
        if same_host_indices.len() > 1 {
            let killed = self.active.name.clone();
            let idx = self.active_workspace_idx;
            let pos = same_host_indices
                .iter()
                .position(|&i| i == idx)
                .unwrap_or(0);
            let neighbor = if pos > 0 {
                same_host_indices[pos - 1]
            } else {
                same_host_indices[1]
            };
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            if !matches!(killed.as_str(), "*scratch*" | "*Messages*")
                && !self.buffer_in_any_other_pane(None, &killed)
                && self.has_buffer(&killed)
            {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }

        if cur_host.is_some()
            && let Some(local_ws_id) = self.preferred_local_workspace_id()
            && let Some(local_idx) = self.workspace_tabs.iter().position(|w| w.id == local_ws_id)
        {
            let killed = self.active.name.clone();
            let dead_idx = self.active_workspace_idx;
            self.swap_workspace_tab_state(local_idx);
            self.sync_active_buffer_to_selected_pane(cx);
            self.workspace_tabs.remove(dead_idx);
            if dead_idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            if !self.buffer_in_any_other_pane(None, &killed) && self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }

        if self.has_unattached_real_buffer_on_active_host(Some(self.selected_pane)) {
            self.kill_active_buffer(cx);
            return;
        }

        if self.workspace_tabs.len() > 1 {
            let killed = self.active.name.clone();
            let idx = self.active_workspace_idx;
            let neighbor = if idx > 0 { idx - 1 } else { 1 };
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            if !matches!(killed.as_str(), "*scratch*" | "*Messages*")
                && !self.buffer_in_any_other_pane(None, &killed)
                && self.has_buffer(&killed)
            {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }

        self.kill_active_buffer(cx);
        self.close_window_or_quit(cx);
    }

    /// Close and kill the active buffer without prompting (used by Ex `:q` /
    /// `:q!` / `:wq` / `:wq!` after their own modified-buffer checks when
    /// another real buffer remains open):
    /// - In a split pane with no previous buffer in its pane history, collapse
    ///   the split and kill the buffer.
    /// - In a sole-pane workspace tab among multiple workspace tabs with no
    ///   previous buffer in its pane history, close the tab (switching to an
    ///   adjacent tab) and kill the buffer.
    /// - Otherwise, kill the active buffer in place.
    pub(in crate::editor) fn close_active_buffer_without_confirm(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let pane_has_prev = self.pane_previous_buffer(self.selected_pane).is_some();
        if self.layout.leaves().len() >= 2 && !pane_has_prev {
            let killed = self.active.name.clone();
            self.close_pane_if_not_sole(self.selected_pane, cx);
            if self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            return;
        }
        let cur_host = self
            .active_workspace_host()
            .remote_alias()
            .map(str::to_string);
        let same_host_indices: Vec<usize> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.host.remote_alias() == cur_host.as_deref())
            .map(|(i, _)| i)
            .collect();
        if same_host_indices.len() > 1 && self.layout.leaves().len() < 2 && !pane_has_prev {
            let killed = self.active.name.clone();
            let idx = self.active_workspace_idx;
            let pos = same_host_indices
                .iter()
                .position(|&i| i == idx)
                .unwrap_or(0);
            let neighbor = if pos > 0 {
                same_host_indices[pos - 1]
            } else {
                same_host_indices[1]
            };
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            if self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }
        self.kill_active_buffer(cx);
    }

    /// Most recent live real (`Primary`) buffer previously displayed in
    /// `pane_id` (within the active workspace's host domain) that is not
    /// currently displayed in any other pane (in this tab group or another).
    pub(in crate::editor) fn pane_previous_buffer(&self, pane_id: usize) -> Option<String> {
        let pane = self.pane(pane_id)?;
        let cur_host = self.active_workspace_host().remote_alias();
        pane.history
            .iter()
            .rev()
            .find(|name| {
                **name != pane.buffer
                    && self.doc_by_name(name).is_some_and(|d| {
                        d.remote.as_deref().map(|r| r.host_alias.as_str()) == cur_host
                            && Self::is_real_buffer_doc(d)
                    })
                    && !self.buffer_in_any_other_pane(Some(pane_id), name)
            })
            .cloned()
    }

    /// The [`Document`] pane `id` displays: the live active buffer for the
    /// selected pane (and any pane showing the active buffer), else the pane's
    /// inactive document — falling back to the active one if it can't be found.
    pub(in crate::editor) fn pane_doc(&self, id: usize) -> &Document {
        match self.pane(id) {
            Some(p) if p.buffer != self.active.name => {
                self.inactive_doc(&p.buffer).unwrap_or(&self.active)
            }
            _ => &self.active,
        }
    }

    /// Whether pane `id` is the selected window (where editing/cursor live).
    pub fn pane_is_selected(&self, id: usize) -> bool {
        id == self.selected_pane
    }

    /// The buffer a pane displays: the live active buffer for the selected pane
    /// (and any pane showing the active buffer), else the inactive [`Document`].
    pub fn pane_buffer(&self, id: usize) -> &Buffer {
        &self.pane_doc(id).buffer
    }

    /// The pane's major (topmost) mode name, resolved like [`pane_buffer`] so an
    /// inactive pane reports its own buffer's mode. Drives per-major-mode display
    /// options such as line numbers (`Self::line_numbers_for`).
    pub fn pane_major_mode(&self, id: usize) -> Option<&str> {
        self.pane_doc(id).modes.names().last().copied()
    }

    pub fn pane_point(&self, id: usize) -> usize {
        if id == self.selected_pane {
            self.cursor_offset()
        } else {
            self.pane(id).map_or(0, |p| p.point)
        }
    }

    pub fn pane_selection(&self, id: usize) -> Range<usize> {
        if id == self.selected_pane {
            // Block-wise Visual draws its own rectangular highlight
            // (`pane_visual_block`), so suppress the contiguous range here.
            if matches!(self.evil, EvilState::VisualBlock) || self.rect_mark_active() {
                return 0..0;
            }
            // Inclusive of the grapheme under the block cursor in evil Visual.
            self.visual_region()
        } else {
            0..0
        }
    }

    pub fn pane_scroll(&self, id: usize) -> Pixels {
        if id == self.selected_pane {
            self.active.scroll_offset
        } else {
            self.pane(id).map_or(px(0.), |p| p.scroll)
        }
    }

    pub fn pane_highlights(&self, id: usize, range: Range<usize>) -> Vec<HlSpan> {
        let doc = self.pane_doc(id);
        match &doc.highlighter {
            Some(h) => h.spans_in(doc.buffer.rope(), range),
            None => Vec::new(),
        }
    }

    /// Virtual suffix text + face for `line` (selected/active buffer only).
    pub fn line_suffix(&self, line: usize) -> Option<(&str, &str)> {
        self.active
            .overlays
            .suffixes
            .get(&line)
            .map(|(t, f)| (t.as_ref(), f.as_ref()))
    }

    /// Whole-line face override for a pane (only the selected/active buffer
    /// carries Scheme-set line faces today).
    pub fn pane_line_face(&self, id: usize, line: usize) -> Option<&str> {
        self.pane_line_faces(id)
            .get(&line)
            .map(SharedString::as_ref)
    }

    /// The line-face map for pane `id` — the live one if selected, else the
    /// pane's inactive document (so a special buffer keeps its colors when it's
    /// not the focused window — e.g. a tree sidebar).
    pub(in crate::editor) fn pane_line_faces(&self, id: usize) -> &HashMap<usize, SharedString> {
        &self.pane_doc(id).line_faces
    }

    /// Per-line icons `(char_col, asset_name, tint_face)` for pane `id` — same
    /// active/inactive resolution as the faces. A `None` face means "use the
    /// line's face".
    pub fn pane_line_icons(
        &self,
        id: usize,
        line: usize,
    ) -> impl Iterator<Item = (usize, &str, Option<&str>)> {
        let icons = &self.pane_doc(id).line_icons;
        icons
            .get(&line)
            .into_iter()
            .flatten()
            .map(|(col, name, face)| (*col, name.as_ref(), face.as_ref().map(SharedString::as_ref)))
    }

    /// Gutter dot faces (breakpoint signs, `set-gutter-dot`) for pane `id` —
    /// same active/inactive resolution as the faces, so a source file keeps
    /// its breakpoint dots in an unfocused window.
    pub fn pane_gutter_dots(&self, id: usize) -> &HashMap<usize, SharedString> {
        &self.pane_doc(id).gutter_dots
    }

    /// Working-tree-vs-HEAD gutter marks for pane `id` (git-gutter / diff-hl),
    /// resolved active/inactive like the line faces so an unfocused window keeps
    /// its file's marks.
    pub fn pane_diff_marks(&self, id: usize) -> &HashMap<usize, DiffMark> {
        &self.pane_doc(id).diff_marks
    }

    pub fn pane_diagnostics(&self, id: usize) -> Vec<Diagnostic> {
        if id == self.selected_pane {
            self.active_diagnostics()
        } else {
            Vec::new()
        }
    }

    /// Record a pane's painted bounds (called by every pane's element each
    /// frame) so clicks can be routed to the pane under the cursor.
    pub fn report_pane_bounds(&mut self, id: usize, bounds: Bounds<Pixels>) {
        match self.pane_bounds.iter_mut().find(|(pid, _)| *pid == id) {
            Some(entry) => entry.1 = bounds,
            None => self.pane_bounds.push((id, bounds)),
        }
    }

    /// The pane whose painted bounds contain `pos` (existing panes only).
    pub(in crate::editor) fn pane_at_position(&self, pos: Point<Pixels>) -> Option<usize> {
        let zoomed = self.zoomed_pane();
        self.pane_bounds
            .iter()
            .find(|(id, b)| {
                zoomed.is_none_or(|z| *id == z)
                    && b.contains(&pos)
                    && self.panes.iter().any(|p| p.id == *id)
            })
            .map(|(id, _)| *id)
    }

    /// Hit-test a dragged buffer at window coordinate `pos` against all other
    /// live pane cards, returning the target pane id and split edge.
    pub(in crate::editor) fn pane_drag_target_at(
        &self,
        source_pane: usize,
        pos: Point<Pixels>,
    ) -> Option<(usize, DropZone)> {
        if self.zoomed_pane().is_some() {
            return None;
        }
        let card_bounds = self.pane_card_bounds.borrow();
        if let Some((&id, &bounds)) = card_bounds.iter().find(|&(&id, b)| {
            id != source_pane && b.contains(&pos) && self.panes.iter().any(|p| p.id == id)
        }) {
            return Some((id, drop_zone_for_point(bounds, pos)));
        }
        drop(card_bounds);
        // Fallback for headless tests that populate `pane_bounds` directly.
        self.pane_bounds
            .iter()
            .find(|(id, b)| {
                *id != source_pane && b.contains(&pos) && self.panes.iter().any(|p| p.id == *id)
            })
            .map(|&(id, bounds)| (id, drop_zone_for_point(bounds, pos)))
    }

    /// Move `source_pane` to split `target_pane` along `zone` (left/right/top/bottom)
    /// and keep focus on `source_pane`.
    pub(in crate::editor) fn move_pane_to_split(
        &mut self,
        source_pane: usize,
        target_pane: usize,
        zone: DropZone,
        cx: &mut Context<Self>,
    ) {
        if source_pane == target_pane
            || self.pane(source_pane).is_none()
            || self.pane(target_pane).is_none()
        {
            return;
        }
        self.clear_zoom();
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(source_pane));
        self.layout = layout.move_to_split(source_pane, target_pane, zone);
        self.select_pane(source_pane, cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Save the live point/scroll into the selected pane before leaving it.
    pub(in crate::editor) fn save_selected_pane(&mut self) {
        let (point, scroll) = (self.cursor_offset(), self.active.scroll_offset);
        let selected = self.selected_pane;
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == selected) {
            pane.point = point;
            pane.scroll = scroll;
        }
    }

    /// Split the selected pane along `axis` and open a fresh terminal buffer in
    /// the newly created pane (replacing `*welcome*` in place when it is the
    /// sole disposable placeholder pane).
    pub(in crate::editor) fn split_window_with_terminal(
        &mut self,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        self.split_window_with_terminal_ratio(axis, 0.5, cx);
    }

    /// Like [`Self::split_window_with_terminal`], keeping `ratio` for the
    /// existing pane.
    pub(in crate::editor) fn split_window_with_terminal_ratio(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        if self.multiplexer_client_split_pane(
            Some(self.selected_pane),
            axis,
            Some(ratio),
            Some("term"),
        ) {
            cx.notify();
            return;
        }
        if self.panes.len() == 1 && self.active.name == "*welcome*" {
            self.mark_pane_ephemeral(self.selected_pane);
            self.publish_point();
            self.script.dispatch_action("term", None);
            return;
        }
        let new_id = self.next_pane_id;
        self.split_window_ratio(axis, ratio, cx);
        self.mark_pane_ephemeral(new_id);
        self.select_pane(new_id, cx);
        self.publish_point();
        self.script.dispatch_action("term", None);
    }

    /// `C-x 2` / `C-x 3`: split the selected window, the new pane cloning the
    /// current buffer/point/scroll.
    pub(in crate::editor) fn split_window(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        self.split_window_ratio(axis, 0.5, cx);
    }

    /// Like `split_window`, but the existing (selected) pane keeps `ratio` of the
    /// extent — e.g. 0.25 for a narrow sidebar created by `open-file-other-window`.
    pub(in crate::editor) fn split_window_ratio(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        if !self.suppress_tab_group_shift
            && self.multiplexer_client_split_pane(
                Some(self.selected_pane),
                axis,
                Some(ratio),
                Some("same"),
            )
        {
            cx.notify();
            return;
        }
        self.split_window_ratio_local(axis, ratio, cx);
    }

    /// Always split the local pane tree directly without forwarding to a remote
    /// multiplexer host (used by host-side split handling and local context-menu
    /// "Open in Split").
    pub(in crate::editor) fn split_window_ratio_local(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        // Same bounds every other split path uses; NaN falls back to even.
        let ratio = if ratio.is_finite() {
            ratio.clamp(0.1, 0.9)
        } else {
            0.5
        };
        self.save_selected_pane();
        let new_id = self.next_pane_id;
        self.next_pane_id += 1;
        let buffer = self
            .pane(self.selected_pane)
            .map_or_else(|| self.active.name.clone(), |p| p.buffer.clone());
        self.panes.push(Pane::new(
            new_id,
            buffer,
            self.cursor_offset(),
            self.active.scroll_offset,
        ));
        self.clear_zoom();
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(self.selected_pane));
        self.layout = layout.split(self.selected_pane, axis, new_id, ratio);
        self.sync_tab_groups();
        cx.notify();
    }

    /// `C-x o`: select the next pane in cycle order, activating its buffer.
    pub(in crate::editor) fn other_window(&mut self, cx: &mut Context<Self>) {
        self.cycle_window(1, cx);
    }

    /// Select the window `step` places along the layout order (wrapping).
    fn cycle_window(&mut self, step: isize, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return;
        }
        let pos = leaves
            .iter()
            .position(|&id| id == self.selected_pane)
            .unwrap_or(0);
        let next = (pos as isize + step).rem_euclid(leaves.len() as isize) as usize;
        self.select_pane(leaves[next], cx);
    }

    /// Make pane `id` the selected window: save the old pane, activate the
    /// target's buffer if different, and restore the target's point/scroll.
    pub(in crate::editor) fn select_pane(&mut self, id: usize, cx: &mut Context<Self>) {
        // An id that no longer names a pane (a stale `select-window` queued
        // before its window was deleted) must not become the selection: no
        // pane would then own the cursor or the keyboard.
        if id == self.selected_pane || self.pane(id).is_none() {
            return;
        }
        self.save_selected_pane();
        self.last_pane = Some(self.selected_pane);
        if self.zoomed_pane.is_some_and(|z| z != id) {
            self.clear_zoom();
        }
        let target_buffer = self.pane(id).map(|p| p.buffer.clone()).unwrap_or_default();
        let restore = self.pane(id).map(|p| (p.point, p.scroll));
        self.selected_pane = id;
        if target_buffer != self.active.name && !target_buffer.is_empty() {
            // Pane focus moving is not a deliberate buffer switch: the
            // perspectives title bar must not follow a window dance (e.g.
            // compile re-selecting panes) into another project.
            self.switch_to_buffer_ex(&target_buffer, false, cx);
        }
        if let Some((point, scroll)) = restore {
            // The saved point may sit inside a multibyte char of the current
            // text (another window edited the buffer meanwhile): snap it.
            let point = crate::script::snap_byte(self.active.buffer.rope(), point);
            self.move_to(point, cx);
            self.active.scroll_offset = scroll;
        }
        self.multiplexer_host_on_tab_groups_changed();
        cx.notify();
    }

    /// `C-w h/j/k/l`, `windmove-*`: select the window in a direction.
    pub(in crate::editor) fn window_move(&mut self, dir: Dir, cx: &mut Context<Self>) {
        match self.layout.neighbor(self.selected_pane, dir) {
            Some(id) => self.select_pane(id, cx),
            None => self.echo("No window in that direction", cx),
        }
    }

    /// `C-w W`: the previous window in cycle order.
    pub(in crate::editor) fn previous_window(&mut self, cx: &mut Context<Self>) {
        self.cycle_window(-1, cx);
    }

    /// `C-w p`: the previously selected window.
    pub(in crate::editor) fn last_window(&mut self, cx: &mut Context<Self>) {
        match self.last_pane.filter(|id| self.pane(*id).is_some()) {
            Some(id) => self.select_pane(id, cx),
            None => self.echo("No previous window", cx),
        }
    }

    /// `C-w t` / `C-w b`: the top-left / bottom-right window.
    pub(in crate::editor) fn window_corner(&mut self, last: bool, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        let target = if last { leaves.last() } else { leaves.first() };
        if let Some(&id) = target {
            self.select_pane(id, cx);
        }
    }

    /// Reset the split at `path` back to its default proportion (double-click
    /// on the divider gap between two buffers).
    pub(in crate::editor) fn reset_split_ratio(&mut self, path: &[Child], cx: &mut Context<Self>) {
        if self.layout.reset_ratio_at(path) {
            cx.notify();
        }
    }

    /// `C-w =` / `balance-windows`.
    pub(in crate::editor) fn balance_windows(&mut self, cx: &mut Context<Self>) {
        self.clear_zoom();
        self.layout.balance();
        cx.notify();
    }

    /// `C-w _` (height) / `C-w |` (width).
    pub(in crate::editor) fn maximize_window(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        self.clear_zoom();
        self.layout.maximize(self.selected_pane, axis);
        cx.notify();
    }

    /// `C-w H/J/K/L`: move the window to the far left/bottom/top/right.
    pub(in crate::editor) fn move_window_far(&mut self, dir: Dir, cx: &mut Context<Self>) {
        self.clear_zoom();
        let cur = self.selected_pane;
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(cur));
        self.layout = layout.move_far(cur, dir);
        cx.notify();
    }

    /// `C-w x`: exchange this window with the next one (the cursor stays with
    /// its buffer, which moves to the other place).
    pub(in crate::editor) fn exchange_window(&mut self, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return;
        }
        self.clear_zoom();
        let cur = self.selected_pane;
        let pos = leaves.iter().position(|&id| id == cur).unwrap_or(0);
        let other = leaves[(pos + 1) % leaves.len()];
        let map = HashMap::from([(cur, other), (other, cur)]);
        self.layout.relabel(&map);
        cx.notify();
    }

    /// `C-w r` / `C-w R`: rotate the windows (their places shift by one).
    pub(in crate::editor) fn rotate_windows(&mut self, downward: bool, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        let n = leaves.len();
        if n < 2 {
            return;
        }
        self.clear_zoom();
        // The window at place i moves to place i+1 (downward) or i-1.
        let map: HashMap<usize, usize> = (0..n)
            .map(|i| {
                let from = if downward {
                    (i + n - 1) % n
                } else {
                    (i + 1) % n
                };
                (leaves[i], leaves[from])
            })
            .collect();
        self.layout.relabel(&map);
        cx.notify();
    }

    /// `C-w n` / `:new`: split and edit a new, empty buffer.
    pub(in crate::editor) fn new_window_buffer(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        if self.multiplexer_client_split_pane(Some(self.selected_pane), axis, None, Some("new")) {
            cx.notify();
            return;
        }
        self.split_window_ratio_local(axis, 0.5, cx);
        let mut n = 1;
        let name = loop {
            let candidate = if n == 1 {
                "[No Name]".to_string()
            } else {
                format!("[No Name]<{n}>")
            };
            if !self.has_buffer(&candidate) {
                break candidate;
            }
            n += 1;
        };
        // Show the new buffer in the NEW pane (the split's second half).
        let leaves = self.layout.leaves();
        if let Some(&newest) = leaves.iter().max() {
            self.mark_pane_ephemeral(newest);
            self.select_pane(newest, cx);
        }
        self.switch_to_doc(make_document(name, None, ""));
        cx.notify();
    }

    /// `:wincmd {c}` — the `C-w {c}` window command, by letter.
    pub(in crate::editor) fn run_wincmd(&mut self, arg: &str, cx: &mut Context<Self>) {
        match arg.trim() {
            "h" => self.window_move(Dir::Left, cx),
            "j" => self.window_move(Dir::Down, cx),
            "k" => self.window_move(Dir::Up, cx),
            "l" => self.window_move(Dir::Right, cx),
            "w" => self.other_window(cx),
            "W" => self.previous_window(cx),
            "p" => self.last_window(cx),
            "t" => self.window_corner(false, cx),
            "b" => self.window_corner(true, cx),
            "s" | "S" => self.split_window(SplitAxis::Vertical, cx),
            "v" => self.split_window(SplitAxis::Horizontal, cx),
            "n" => self.new_window_buffer(SplitAxis::Vertical, cx),
            "c" | "q" => self.delete_window(cx),
            "o" => self.delete_other_windows(cx),
            "=" => self.balance_windows(cx),
            "_" => self.maximize_window(SplitAxis::Vertical, cx),
            "|" => self.maximize_window(SplitAxis::Horizontal, cx),
            "+" => self.resize_window(SplitAxis::Vertical, 0.05, cx),
            "-" => self.resize_window(SplitAxis::Vertical, -0.05, cx),
            ">" => self.resize_window(SplitAxis::Horizontal, 0.05, cx),
            "<" => self.resize_window(SplitAxis::Horizontal, -0.05, cx),
            "H" => self.move_window_far(Dir::Left, cx),
            "J" => self.move_window_far(Dir::Down, cx),
            "K" => self.move_window_far(Dir::Up, cx),
            "L" => self.move_window_far(Dir::Right, cx),
            "x" => self.exchange_window(cx),
            "r" => self.rotate_windows(true, cx),
            "R" => self.rotate_windows(false, cx),
            other => self.echo(format!("Unknown wincmd: {other}"), cx),
        }
    }

    /// Remove pane `pane_id` from the active workspace tab when at least one
    /// other pane remains. If `pane_id` is the selected pane, selects a
    /// neighbor; otherwise keeps the current selection untouched. Returns
    /// `true` when the pane was removed.
    pub(in crate::editor) fn close_pane_if_not_sole(
        &mut self,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return false;
        }
        let Some(pos) = leaves.iter().position(|&id| id == pane_id) else {
            return false;
        };
        let neighbor = leaves[if pos == 0 { 1 } else { pos - 1 }];
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(neighbor));
        if let Some(l) = layout.remove(pane_id) {
            self.layout = l;
        }
        self.panes.retain(|p| p.id != pane_id);
        if self.zoomed_pane == Some(pane_id) || self.layout.leaves().len() < 2 {
            self.clear_zoom();
        }
        self.pane_bounds.retain(|(id, _)| *id != pane_id);
        self.pane_card_bounds.borrow_mut().remove(&pane_id);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id != pane_id);
        if self.split_hold_pending.is_some_and(|(id, _)| id == pane_id) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid == pane_id
        ) {
            self.new_buffer_menu_fold();
        }
        if self.hovered_pane_title == Some(pane_id) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header == Some(pane_id) {
            self.hovered_pane_header = None;
        }
        if self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.source_pane == pane_id)
        {
            self.pane_drag = None;
        }
        if self.selected_pane == pane_id {
            self.select_pane(neighbor, cx);
        } else {
            cx.notify();
        }
        if self.last_pane == Some(pane_id) {
            self.last_pane = None;
        }
        self.sync_tab_groups();
        true
    }

    /// Close every split pane displaying buffer `name` across both the active
    /// workspace tab and any inactive workspace tabs, leaving at least one pane
    /// in each workspace tab. Non-selected panes are closed before the selected
    /// pane so focus lands directly on a remaining pane displaying a different
    /// buffer (and never moves if the closed pane was not selected).
    pub(in crate::editor) fn close_panes_showing_buffer(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let non_selected: Vec<usize> = self
            .layout
            .leaves()
            .into_iter()
            .filter(|&id| {
                id != self.selected_pane && self.pane(id).is_some_and(|p| p.buffer == name)
            })
            .collect();
        for id in non_selected {
            self.close_pane_if_not_sole(id, cx);
        }
        if self
            .pane(self.selected_pane)
            .is_some_and(|p| p.buffer == name)
        {
            self.close_pane_if_not_sole(self.selected_pane, cx);
        }

        let mut inactive_changed = false;
        for (idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if idx == self.active_workspace_idx {
                continue;
            }
            let matching: Vec<usize> = {
                let leaves = ws.layout.leaves();
                let mut ids: Vec<usize> = leaves
                    .iter()
                    .copied()
                    .filter(|&id| {
                        id != ws.selected_pane
                            && ws.panes.iter().any(|p| p.id == id && p.buffer == name)
                    })
                    .collect();
                if ws
                    .panes
                    .iter()
                    .any(|p| p.id == ws.selected_pane && p.buffer == name)
                {
                    ids.push(ws.selected_pane);
                }
                ids
            };
            for pane_id in matching {
                let leaves = ws.layout.leaves();
                if leaves.len() < 2 {
                    break;
                }
                let Some(pos) = leaves.iter().position(|&id| id == pane_id) else {
                    continue;
                };
                let neighbor = leaves[if pos == 0 { 1 } else { pos - 1 }];
                let layout = std::mem::replace(&mut ws.layout, WindowLayout::Leaf(neighbor));
                if let Some(l) = layout.remove(pane_id) {
                    ws.layout = l;
                }
                ws.panes.retain(|p| p.id != pane_id);
                if ws.zoomed_pane == Some(pane_id) || ws.layout.leaves().len() < 2 {
                    ws.zoomed_pane = None;
                }
                if ws.selected_pane == pane_id {
                    ws.selected_pane = neighbor;
                }
                if ws.last_pane == Some(pane_id) {
                    ws.last_pane = None;
                }
                inactive_changed = true;
            }
        }
        if inactive_changed {
            self.sync_tab_groups();
            cx.notify();
        }
    }

    /// `C-x 0`: delete the selected window, selecting a neighbor.
    pub(in crate::editor) fn delete_window(&mut self, cx: &mut Context<Self>) {
        if self.multiplexer_client_close_pane(self.selected_pane) {
            cx.notify();
            return;
        }
        if !self.close_pane_if_not_sole(self.selected_pane, cx) {
            self.echo("Can't delete the sole window", cx);
        }
    }

    /// `C-x 1`: delete all other windows, keeping the selected one.
    pub(in crate::editor) fn delete_other_windows(&mut self, cx: &mut Context<Self>) {
        self.save_selected_pane();
        let keep = self.selected_pane;
        self.zoomed_pane = None;
        self.panes.retain(|p| p.id == keep);
        self.pane_card_bounds
            .borrow_mut()
            .retain(|&id, _| id == keep);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id == keep);
        if self.split_hold_pending.is_some_and(|(id, _)| id != keep) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid != keep
        ) {
            self.new_buffer_menu_fold();
        }
        if self.hovered_pane_title != Some(keep) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header != Some(keep) {
            self.hovered_pane_header = None;
        }
        self.pane_drag = None;
        self.layout = WindowLayout::Leaf(keep);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Enlarge/shrink the selected window along an axis (Emacs `enlarge-window`
    /// etc.): nudge the nearest matching split's ratio toward/away from this pane.
    pub(in crate::editor) fn resize_window(
        &mut self,
        axis: SplitAxis,
        delta: f32,
        cx: &mut Context<Self>,
    ) {
        let was_zoomed = self.zoomed_pane.is_some();
        self.clear_zoom();
        if self.layout.resize(self.selected_pane, axis, delta) || was_zoomed {
            cx.notify();
        }
    }

    /// Cancel any in-flight split-button press-and-hold timer.
    pub fn cancel_split_button_hold(&mut self) {
        self.split_hold_pending = None;
        self.split_hold_seq = self.split_hold_seq.wrapping_add(1);
    }

    /// Last painted window bounds of a pane header split button (for tests).
    #[cfg(test)]
    pub(crate) fn split_button_bounds_for_test(
        &self,
        pane_id: usize,
        axis: SplitAxis,
    ) -> Option<Bounds<Pixels>> {
        self.split_button_bounds
            .borrow()
            .get(&(pane_id, axis))
            .copied()
    }

    /// Active pane ids in the current workspace tab (for tests).
    #[cfg(test)]
    pub(crate) fn pane_ids_for_test(&self) -> Vec<usize> {
        self.layout.leaves()
    }

    /// Currently selected pane id (for tests).
    #[cfg(test)]
    pub(crate) fn selected_pane_for_test(&self) -> usize {
        self.selected_pane
    }

    /// Painted window bounds of a pane card (for tests).
    #[cfg(test)]
    pub(crate) fn pane_card_bounds_for_test(&self, pane_id: usize) -> Option<Bounds<Pixels>> {
        self.pane_card_bounds.borrow().get(&pane_id).copied()
    }

    /// Number of workspace tab groups (for tests).
    #[cfg(test)]
    pub(crate) fn workspace_tab_count_for_test(&self) -> usize {
        self.workspace_tabs.len()
    }

    /// Split a specific pane along `axis` (invoked from its header button),
    /// honoring the `split-action[:<mode>]` option:
    /// - `"term"` (default) or any other command name: focus the new split
    ///   pane and dispatch that command
    /// - `"same"` / `"clone"`: mirror the buffer
    /// - `"new"` / `"empty"`: open a fresh empty `[No Name]` buffer
    /// - `"scratch"`: switch the new pane to `*scratch*`
    pub(in crate::editor) fn pane_header_split(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        self.select_pane(pane_id, cx);
        let major = if self.pane_terminal_id(pane_id).is_some() {
            Some("term".to_string())
        } else {
            self.pane_major_mode(pane_id).map(str::to_string)
        };
        let action = cx
            .global::<crate::settings::Settings>()
            .split_action_for(major.as_deref())
            .to_string();
        if self.multiplexer_client_split_pane(Some(pane_id), axis, None, Some(action.trim())) {
            cx.notify();
            return;
        }
        // When `*welcome*` is the sole disposable startup screen, replace it
        // in place instead of stranding `*welcome*` beside a new split.
        let replace_welcome = self.panes.len() == 1 && self.active.name == "*welcome*";
        match action.trim() {
            "same" | "clone" => self.split_window(axis, cx),
            "new" | "empty" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.new_empty_buffer(cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    self.new_window_buffer(axis, cx);
                }
            }
            "prose" | "writer" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.new_prose_buffer(cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.new_prose_buffer(cx);
                    self.clear_pane_ephemeral(new_id);
                }
            }
            "scratch" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.switch_to_buffer_in_current_pane("*scratch*", true, cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.switch_to_buffer_in_current_pane("*scratch*", true, cx);
                    self.clear_pane_ephemeral(new_id);
                }
            }
            cmd => {
                let cmd = match cmd {
                    "" | "new-terminal" => "term",
                    other => other,
                };
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.publish_point();
                    self.script.dispatch_action(cmd, None);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.publish_point();
                    self.script.dispatch_action(cmd, None);
                }
            }
        }
    }

    /// Split `pane_id` along `axis` and open the buffer described by `action`
    /// in the new split pane (invoked from a split button's press-and-hold
    /// new-buffer dropdown menu).
    pub(in crate::editor) fn pane_header_split_with_action(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        action: NewBufferMenuAction,
        cx: &mut Context<Self>,
    ) {
        if self.pane(pane_id).is_none() || !self.layout.contains(pane_id) {
            return;
        }
        self.select_pane(pane_id, cx);
        let remote_action = match &action {
            NewBufferMenuAction::NewEmptyBuffer => "empty".to_string(),
            NewBufferMenuAction::Terminal => "term".to_string(),
            NewBufferMenuAction::NewGridBuffer => "grid".to_string(),
            NewBufferMenuAction::NewProseBuffer => "prose".to_string(),
            NewBufferMenuAction::Scratch => "scratch".to_string(),
            NewBufferMenuAction::Welcome => "welcome".to_string(),
            NewBufferMenuAction::TermProgram(prog) => format!("program:{prog}"),
            NewBufferMenuAction::Command { name, arg } => match arg {
                Some(a) => format!("{name}\0{a}"),
                None => name.clone(),
            },
        };
        if self.multiplexer_client_split_pane(Some(pane_id), axis, None, Some(&remote_action)) {
            cx.notify();
            return;
        }
        let target_id = self.prepare_split_target_pane(pane_id, axis, cx);
        self.open_new_buffer_menu_action(target_id, action, None, cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Either reuse `pane_id` in place when `*welcome*` is the sole disposable
    /// startup pane, or split `axis` and select the freshly created ephemeral
    /// pane, returning the target pane id.
    fn prepare_split_target_pane(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) -> usize {
        let replace_welcome = self.panes.len() == 1 && self.active.name == "*welcome*";
        if replace_welcome {
            self.mark_pane_ephemeral(pane_id);
            pane_id
        } else {
            let new_id = self.next_pane_id;
            self.split_window(axis, cx);
            self.mark_pane_ephemeral(new_id);
            self.select_pane(new_id, cx);
            new_id
        }
    }

    /// Toggle `pane_id` between raw text view and `grid-mode` (invoked from the
    /// pane header's grid icon button — same as `C-c C-t` / `grid-toggle-view`).
    pub(in crate::editor) fn pane_header_toggle_grid(
        &mut self,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) {
        self.select_pane(pane_id, cx);
        if self.active.grid.is_some() {
            self.grid_view_as_text(cx);
        } else {
            self.grid_mode_from_text(cx);
        }
    }

    pub(in crate::editor) fn pane_header_toggle_prose(
        &mut self,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) {
        self.select_pane(pane_id, cx);
        self.prose_toggle_view(cx);
    }

    /// The currently zoomed pane in the active tab group, if zoom is active
    /// and still valid (more than one pane exists and the zoomed pane is in
    /// the layout).
    pub(in crate::editor) fn zoomed_pane(&self) -> Option<usize> {
        let id = self.zoomed_pane?;
        (self.layout.leaves().len() > 1 && self.layout.contains(id) && self.pane(id).is_some())
            .then_some(id)
    }

    /// Exit pane zoom for the active tab group and reset stale painted bounds.
    fn clear_zoom(&mut self) {
        if self.zoomed_pane.take().is_some() {
            self.pane_bounds.clear();
            self.pane_card_bounds.borrow_mut().clear();
        }
    }

    /// Toggle full-frame zoom for `pane_id` within the active tab group
    /// (invoked from the pane header's zoom button). Zooming expands `pane_id`
    /// to fill the frame for this tab group while preserving the split layout;
    /// clicking it again restores the split layout.
    pub(in crate::editor) fn pane_header_toggle_zoom(
        &mut self,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) {
        if self.pane(pane_id).is_none() {
            return;
        }
        if self.zoomed_pane() == Some(pane_id) {
            self.clear_zoom();
            self.multiplexer_host_on_tab_groups_changed();
            cx.notify();
            return;
        }
        self.select_pane(pane_id, cx);
        if self.layout.leaves().len() < 2 {
            self.clear_zoom();
            return;
        }
        self.zoomed_pane = Some(pane_id);
        self.resizing = None;
        self.pane_drag = None;
        self.pane_bounds.retain(|(id, _)| *id == pane_id);
        self.pane_card_bounds
            .borrow_mut()
            .retain(|&id, _| id == pane_id);
        self.multiplexer_host_on_tab_groups_changed();
        cx.notify();
    }

    /// Remove `removed` from the active tab group's layout and pane metadata
    /// (without changing `selected_pane`). Caller must ensure `removed != self.selected_pane`.
    fn remove_active_pane_state(&mut self, removed: usize) {
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(self.selected_pane));
        if let Some(l) = layout.remove(removed) {
            self.layout = l;
        }
        self.panes.retain(|p| p.id != removed);
        self.pane_bounds.retain(|(id, _)| *id != removed);
        self.pane_card_bounds.borrow_mut().remove(&removed);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id != removed);
        if self.split_hold_pending.is_some_and(|(id, _)| id == removed) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid == removed
        ) {
            self.new_buffer_menu_fold();
        }
        if self.last_pane == Some(removed) {
            self.last_pane = None;
        }
        if self.hovered_pane_title == Some(removed) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header == Some(removed) {
            self.hovered_pane_header = None;
        }
        if self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.source_pane == removed)
        {
            self.pane_drag = None;
        }
        if self.zoomed_pane == Some(removed) || self.layout.leaves().len() < 2 {
            self.clear_zoom();
        }
    }

    /// Remove `dead` panes from inactive workspace tab `idx`, dropping the tab
    /// group if zero panes remain. Returns `true` when the tab group itself was
    /// removed (so the caller should keep `idx` unchanged while iterating).
    pub(in crate::editor) fn remove_inactive_workspace_panes(
        &mut self,
        idx: usize,
        dead: &[usize],
    ) -> bool {
        let ws = &mut self.workspace_tabs[idx];
        for &removed in dead {
            let layout = std::mem::replace(&mut ws.layout, WindowLayout::Leaf(0));
            if let Some(l) = layout.remove(removed) {
                ws.layout = l;
            }
            ws.panes.retain(|p| p.id != removed);
            if ws.last_pane == Some(removed) {
                ws.last_pane = None;
            }
            if ws.zoomed_pane == Some(removed) {
                ws.zoomed_pane = None;
            }
        }
        if ws.panes.is_empty() {
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            true
        } else {
            if !ws.panes.iter().any(|p| p.id == ws.selected_pane) {
                ws.selected_pane = ws
                    .layout
                    .leaves()
                    .first()
                    .copied()
                    .unwrap_or(ws.panes[0].id);
            }
            if ws.layout.leaves().len() < 2 {
                ws.zoomed_pane = None;
            }
            false
        }
    }

    /// Collapse every pane displaying any buffer in `buffers` across both the
    /// active tab group (except `self.selected_pane`) and inactive workspace
    /// tab groups. Inactive workspace tab groups left with zero surviving panes
    /// are dropped.
    pub(in crate::editor) fn close_panes_showing_buffers(
        &mut self,
        buffers: &std::collections::HashSet<&str>,
    ) {
        if buffers.is_empty() {
            return;
        }
        let active_dead: Vec<usize> = self
            .panes
            .iter()
            .filter(|p| p.id != self.selected_pane && buffers.contains(p.buffer.as_str()))
            .map(|p| p.id)
            .collect();
        for removed in active_dead {
            self.remove_active_pane_state(removed);
        }

        let mut idx = 0;
        while idx < self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                idx += 1;
                continue;
            }
            let dead: Vec<usize> = self.workspace_tabs[idx]
                .panes
                .iter()
                .filter(|p| buffers.contains(p.buffer.as_str()))
                .map(|p| p.id)
                .collect();
            if dead.is_empty() || !self.remove_inactive_workspace_panes(idx, &dead) {
                idx += 1;
            }
        }
    }

    /// Collapse any non-selected pane showing `name` that has no other live
    /// previous buffer in its pane history (mirroring [`Self::pane_header_close`]
    /// for inactive panes and inactive workspace tab groups).
    pub(in crate::editor) fn close_empty_panes_showing_buffer(&mut self, name: &str) {
        let active_dead: Vec<usize> = self
            .panes
            .iter()
            .filter(|p| {
                p.id != self.selected_pane
                    && p.buffer == name
                    && self.pane_previous_buffer(p.id).is_none()
            })
            .map(|p| p.id)
            .collect();
        for removed in active_dead {
            self.remove_active_pane_state(removed);
        }

        let mut idx = 0;
        while idx < self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                idx += 1;
                continue;
            }
            let ws_host = self.workspace_tabs[idx]
                .host
                .remote_alias()
                .map(str::to_string);
            let dead: Vec<usize> = {
                let ws_panes = &self.workspace_tabs[idx].panes;
                ws_panes
                    .iter()
                    .filter(|p| {
                        p.buffer == name
                            && !p.history.iter().rev().any(|prev| {
                                prev != name
                                    && self.doc_by_name(prev).is_some_and(|d| {
                                        d.remote.as_deref().map(|r| r.host_alias.as_str())
                                            == ws_host.as_deref()
                                            && Self::is_real_buffer_doc(d)
                                    })
                                    && !ws_panes
                                        .iter()
                                        .any(|other| other.id != p.id && other.buffer == *prev)
                            })
                    })
                    .map(|p| p.id)
                    .collect()
            };
            if dead.is_empty() || !self.remove_inactive_workspace_panes(idx, &dead) {
                idx += 1;
            }
        }
    }

    /// Close `pane_id`'s current buffer (always killing the buffer, never just
    /// hiding it), cascading cleanly through pane history → collapse split →
    /// close tab group → close window / Macros instead of dropping into
    /// `*scratch*` or `*Messages*`.
    pub(in crate::editor) fn pane_header_close(&mut self, pane_id: usize, cx: &mut Context<Self>) {
        self.select_pane(pane_id, cx);
        if self.multiplexer_client_close_pane(pane_id) {
            cx.notify();
            return;
        }
        self.kill_buffer(cx);
    }

    /// Whether `pane_id` displays the dired file-tree sidebar buffer, whose
    /// buffer title bar renders only its left icon (no title text) and a single
    /// top-right close (`x`) button.
    pub(in crate::editor) fn pane_has_minimal_icon_only_header(&self, pane_id: usize) -> bool {
        is_dired_file_tree_doc(self.pane_doc(pane_id))
    }
}
