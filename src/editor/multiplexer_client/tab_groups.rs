//! Remote workspace tab-group layout sync, buffer open/rename/save/kill, and scroll/eval routing.

use super::*;

impl Editor {
    fn build_window_layout_from_wire(
        wire: &WirePaneLayout,
        id_to_name: &HashMap<BufferId, String>,
        prev_panes: &[Pane],
        panes: &mut Vec<Pane>,
        max_pane_id: &mut usize,
    ) -> Option<WindowLayout> {
        match wire {
            WirePaneLayout::Leaf { pane_id, buf_id } => {
                let name = id_to_name.get(buf_id)?.clone();
                *max_pane_id = (*max_pane_id).max(*pane_id);
                let pane = if let Some(existing) = prev_panes
                    .iter()
                    .find(|p| p.id == *pane_id && p.buffer == name)
                {
                    existing.clone()
                } else {
                    Pane::new(*pane_id, name, 0, px(0.))
                };
                panes.push(pane);
                Some(WindowLayout::Leaf(*pane_id))
            }
            WirePaneLayout::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                let la = Self::build_window_layout_from_wire(
                    a,
                    id_to_name,
                    prev_panes,
                    panes,
                    max_pane_id,
                );
                let lb = Self::build_window_layout_from_wire(
                    b,
                    id_to_name,
                    prev_panes,
                    panes,
                    max_pane_id,
                );
                match (la, lb) {
                    (Some(a), Some(b)) => {
                        let r = if ratio.is_finite() {
                            ratio.clamp(0.1, 0.9)
                        } else {
                            0.5
                        };
                        let default_ratio = ((r - 0.5).abs() > 1e-4).then_some(r);
                        Some(WindowLayout::Split {
                            axis: SplitAxis::from_vertical(*vertical),
                            ratio: r,
                            default_ratio,
                            a: Box::new(a),
                            b: Box::new(b),
                        })
                    }
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }

    fn layout_matches_wire(
        layout: &WindowLayout,
        panes: &[Pane],
        wire: &WirePaneLayout,
        id_to_name: &HashMap<BufferId, String>,
    ) -> bool {
        match (layout, wire) {
            (WindowLayout::Leaf(pid), WirePaneLayout::Leaf { pane_id, buf_id }) => {
                *pid == *pane_id
                    && id_to_name.get(buf_id).is_some_and(|want| {
                        panes
                            .iter()
                            .find(|p| p.id == *pid)
                            .is_some_and(|p| p.buffer == *want)
                    })
            }
            (
                WindowLayout::Split {
                    axis, a: la, b: lb, ..
                },
                WirePaneLayout::Split {
                    vertical,
                    a: wa,
                    b: wb,
                    ..
                },
            ) => {
                axis.is_vertical() == *vertical
                    && Self::layout_matches_wire(la, panes, wa, id_to_name)
                    && Self::layout_matches_wire(lb, panes, wb, id_to_name)
            }
            _ => false,
        }
    }

    /// Open (or switch to) remote workspace tab group `group_id` on host
    /// `alias`, recreating its split-pane layout and subscribing to every
    /// buffer displayed in its panes while preserving local workspace tabs.
    pub(crate) fn multiplexer_open_remote_tab_group(
        &mut self,
        alias: &str,
        group_id: u64,
        focus_pane_id: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((connected, handle, group, summaries)) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .and_then(|c| {
                let g = c
                    .remote_tab_groups
                    .iter()
                    .find(|g| g.id == group_id)?
                    .clone();
                let mut map: HashMap<BufferId, BufferSummary> = HashMap::new();
                for (_, bid) in g.layout.leaves() {
                    if let Some(s) = c.remote_buffers.iter().find(|b| b.buf_id == bid) {
                        map.insert(bid, s.clone());
                    }
                }
                Some((c.connected, c.handle.clone(), g, map))
            })
        else {
            return false;
        };

        let mut id_to_name: HashMap<BufferId, String> = HashMap::new();
        for (bid, summary) in &summaries {
            let full = self.ensure_remote_proxy_doc(alias, summary, connected, &handle);
            id_to_name.insert(*bid, full);
        }
        if id_to_name.is_empty() {
            return false;
        }

        let existing_idx = self
            .workspace_tabs
            .iter()
            .position(|w| w.host.matches_remote_group(alias, group_id));

        // If this remote tab group is already materialized and its layout still
        // matches the host's layout, simply switch to it (preserving any local
        // scroll/cursor/resize adjustments) and focus `focus_pane_id` if given.
        if let Some(idx) = existing_idx {
            let matches = if idx == self.active_workspace_idx {
                Self::layout_matches_wire(&self.layout, &self.panes, &group.layout, &id_to_name)
            } else {
                let ws = &self.workspace_tabs[idx];
                Self::layout_matches_wire(&ws.layout, &ws.panes, &group.layout, &id_to_name)
            };
            if matches {
                if idx != self.active_workspace_idx {
                    self.swap_workspace_tab_state(idx);
                    self.sync_active_buffer_to_selected_pane(cx);
                }
                if let Some(pid) = focus_pane_id
                    && self.pane(pid).is_some()
                {
                    self.select_pane(pid, cx);
                }
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.last_active_remote_group_id = Some(group_id);
                }
                self.sync_tab_groups();
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
                return true;
            }
        }

        // Snapshot previous panes from this remote tab group (if already materialized)
        // so matching panes preserve their cursor/scroll/history.
        let (prev_panes, prev_selected) = match existing_idx {
            Some(idx) if idx == self.active_workspace_idx => {
                self.save_selected_pane();
                (self.panes.clone(), Some(self.selected_pane))
            }
            Some(idx) => (
                self.workspace_tabs[idx].panes.clone(),
                Some(self.workspace_tabs[idx].selected_pane),
            ),
            None => (Vec::new(), None),
        };

        let mut new_panes = Vec::new();
        let mut max_pane_id = 0usize;
        let Some(new_layout) = Self::build_window_layout_from_wire(
            &group.layout,
            &id_to_name,
            &prev_panes,
            &mut new_panes,
            &mut max_pane_id,
        ) else {
            return false;
        };

        let selected_pane = focus_pane_id
            .filter(|&pid| new_layout.contains(pid))
            .or_else(|| prev_selected.filter(|&pid| new_layout.contains(pid)))
            .or_else(|| {
                new_layout
                    .contains(group.selected_pane)
                    .then_some(group.selected_pane)
            })
            .or_else(|| new_panes.first().map(|p| p.id))
            .unwrap_or(0);
        let zoomed_pane = if focus_pane_id.is_some() {
            None
        } else {
            group
                .zoomed_pane
                .filter(|&z| new_layout.leaves().len() > 1 && new_layout.contains(z))
        };

        let target_idx = if let Some(idx) = existing_idx {
            idx
        } else {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.push(WorkspaceTab {
                id: ws_id,
                host: WorkspaceHost::RemoteTabGroup {
                    alias: alias.to_string(),
                    group_id,
                },
                panes: Vec::new(),
                layout: WindowLayout::Leaf(0),
                selected_pane: 0,
                zoomed_pane: None,
                last_pane: None,
                next_pane_id: 1,
                winner: winner::Winner::default(),
                show_non_primary: group.show_non_primary,
            });
            self.workspace_tabs.len() - 1
        };

        self.workspace_tabs[target_idx].show_non_primary = group.show_non_primary;
        if target_idx != self.active_workspace_idx {
            self.swap_workspace_tab_state(target_idx);
        }
        self.layout = new_layout;
        self.panes = new_panes;
        self.selected_pane = selected_pane;
        self.zoomed_pane = zoomed_pane;
        self.last_pane = None;
        self.next_pane_id = max_pane_id.saturating_add(1);
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;

        self.sync_active_buffer_to_selected_pane(cx);
        if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
            conn.last_active_remote_group_id = Some(group_id);
        }
        self.sync_buffers();
        self.publish_multiplexer_ui_snapshot();
        cx.notify();
        true
    }

    /// Next or previous visible remote tab group ID for `alias`, used by
    /// `next_workspace_tab` / `previous_workspace_tab` while viewing a remote host.
    pub(in crate::editor) fn adjacent_remote_tab_group_id(
        &self,
        alias: &str,
        current_group_id: u64,
        step: isize,
    ) -> Option<u64> {
        let conn = self.multiplexer_clients.connections.get(alias)?;
        let ids: Vec<u64> = conn
            .remote_tab_groups
            .iter()
            .filter(|g| conn.tab_group_is_visible(g))
            .map(|g| g.id)
            .collect();
        if ids.len() <= 1 {
            return None;
        }
        let pos = ids
            .iter()
            .position(|&id| id == current_group_id)
            .unwrap_or(0);
        let next = (pos as isize + step).rem_euclid(ids.len() as isize) as usize;
        Some(ids[next])
    }

    /// Close a remote tab group pill: kills remote buffers exclusive to
    /// `group_id` (confirming first if any non-terminal buffer is modified),
    /// and removes the client's materialized workspace tab for `(alias, group_id)`.
    pub(crate) fn multiplexer_close_remote_tab_group(
        &mut self,
        alias: &str,
        group_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            return;
        };
        let Some(group) = conn.remote_tab_groups.iter().find(|g| g.id == group_id) else {
            return;
        };
        let mut closing_ids: Vec<BufferId> = Vec::new();
        for (_, bid) in group.layout.leaves() {
            if !closing_ids.contains(&bid) {
                closing_ids.push(bid);
            }
        }
        let other_ids: HashSet<BufferId> = conn
            .remote_tab_groups
            .iter()
            .filter(|g| g.id != group_id)
            .flat_map(|g| g.layout.leaves().into_iter().map(|(_, bid)| bid))
            .collect();
        let exclusive: Vec<(BufferId, String, bool)> = closing_ids
            .into_iter()
            .filter(|bid| !other_ids.contains(bid))
            .filter_map(|bid| {
                let s = conn.remote_buffers.iter().find(|b| b.buf_id == bid)?;
                let needs_confirm = s.modified && s.kind != BufferKind::Terminal;
                Some((bid, s.name.clone(), needs_confirm))
            })
            .collect();

        for (bid, remote_name, remote_modified) in &exclusive {
            let full_name = remote_buffer_name(alias, remote_name);
            let local_needs_confirm = self
                .doc(&full_name)
                .is_some_and(buffers::doc_needs_kill_confirm);
            if *remote_modified || local_needs_confirm {
                self.open_confirm(
                    &format!("Buffer {full_name} modified; kill on host anyway?"),
                    PendingAction::KillRemoteBuffer {
                        alias: alias.to_string(),
                        buf_id: *bid,
                        full_name,
                    },
                    cx,
                );
                return;
            }
        }

        // Remove any materialized remote workspace tab for `(alias, group_id)`
        // before killing its exclusive buffers.
        let neighbor_gid = self.adjacent_remote_tab_group_id(alias, group_id, -1);
        if let Some(ws_idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.host.matches_remote_group(alias, group_id))
        {
            if ws_idx == self.active_workspace_idx {
                if let Some(next_gid) = neighbor_gid {
                    self.multiplexer_open_remote_tab_group(alias, next_gid, None, cx);
                } else if let Some(local_id) = self.preferred_local_workspace_id() {
                    self.switch_workspace_tab(local_id, cx);
                }
            }
            if let Some(rm_idx) = self
                .workspace_tabs
                .iter()
                .position(|w| w.host.matches_remote_group(alias, group_id))
                && rm_idx != self.active_workspace_idx
            {
                self.workspace_tabs.remove(rm_idx);
                if rm_idx < self.active_workspace_idx {
                    self.active_workspace_idx -= 1;
                }
            }
        }

        let supports_close_tab_group = self.remote_host_supports_close_tab_group(alias);
        if supports_close_tab_group {
            if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                conn.handle.send(ClientMsg::CloseTabGroup {
                    tab_group_id: group_id,
                });
            }
            for (_, remote_name, _) in exclusive {
                let full_name = remote_buffer_name(alias, &remote_name);
                if self.has_buffer(&full_name) {
                    self.kill_buffer_named(&full_name, cx);
                }
            }
        } else {
            for (bid, remote_name, _) in exclusive {
                let full_name = remote_buffer_name(alias, &remote_name);
                self.multiplexer_kill_remote_buffer(alias, bid, &full_name, cx);
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Apply a fresh `tab_groups` snapshot from host `alias`, pruning deleted
    /// remote workspace tabs and refreshing the currently active remote tab
    /// group if its split layout changed on the host.
    pub(in crate::editor) fn apply_remote_tab_groups_update(
        &mut self,
        alias: &str,
        tab_groups: Vec<WireTabGroup>,
        cx: &mut Context<Self>,
    ) {
        let prev_groups = if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
            std::mem::replace(&mut conn.remote_tab_groups, tab_groups)
        } else {
            return;
        };

        let live_ids: HashSet<u64> = self
            .multiplexer_clients
            .connections
            .get(alias)
            .map(|c| c.remote_tab_groups.iter().map(|g| g.id).collect())
            .unwrap_or_default();

        // Prune inactive materialized workspace tabs whose remote group was removed.
        let active_id = self
            .workspace_tabs
            .get(self.active_workspace_idx)
            .map(|w| w.id);
        self.workspace_tabs.retain(|w| {
            if Some(w.id) == active_id {
                return true;
            }
            !matches!(
                &w.host,
                WorkspaceHost::RemoteTabGroup {
                    alias: a,
                    group_id: gid,
                } if a == alias && !live_ids.contains(gid)
            )
        });
        if let Some(aid) = active_id
            && let Some(new_idx) = self.workspace_tabs.iter().position(|w| w.id == aid)
        {
            self.active_workspace_idx = new_idx;
        }

        // If the client just requested a new tab group on `alias`, switch into
        // the newly added tab group automatically. Prefer the highest newly
        // allocated group ID so any existing buffers promoted into tab groups
        // (with lower IDs) during the single->multi transition are skipped in
        // favor of the newly created tab group.
        if self.multiplexer_clients.pending_new_tab_group.remove(alias) {
            let prev_ids: HashSet<u64> = prev_groups.iter().map(|g| g.id).collect();
            let new_gid = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|c| {
                    c.remote_tab_groups
                        .iter()
                        .filter(|g| !prev_ids.contains(&g.id))
                        .max_by_key(|g| g.id)
                        .or_else(|| c.remote_tab_groups.last())
                        .map(|g| g.id)
                });
            if let Some(gid) = new_gid {
                self.multiplexer_open_remote_tab_group(alias, gid, None, cx);
                return;
            }
        }

        // If the client just requested a split pane on `alias`, materialize /
        // refresh that remote tab group and focus the newly created pane.
        if let Some(target_gid_hint) = self.multiplexer_clients.pending_split_pane.remove(alias) {
            let active_remote_buf_id = self
                .active
                .remote
                .as_deref()
                .filter(|r| r.host_alias == alias)
                .map(|r| r.remote_buf_id);
            let split_target = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|c| {
                    let group = target_gid_hint
                        .and_then(|gid| c.remote_tab_groups.iter().find(|g| g.id == gid))
                        .or_else(|| {
                            // Prefer a multi-pane group containing the active
                            // remote buffer whose leaf count grew (handles
                            // promoting an unattached buffer and splitting it).
                            active_remote_buf_id.and_then(|bid| {
                                c.remote_tab_groups.iter().find(|g| {
                                    g.layout.leaf_count() >= 2
                                        && g.layout.find_buffer_pane(bid).is_some()
                                        && prev_groups.iter().find(|p| p.id == g.id).is_none_or(
                                            |p| {
                                                g.layout.leaf_count() > p.layout.leaf_count()
                                                    || p.layout != g.layout
                                            },
                                        )
                                })
                            })
                        })
                        .or_else(|| {
                            // Next prefer any group that gained panes.
                            c.remote_tab_groups.iter().find(|g| {
                                g.layout.leaf_count() >= 2
                                    && prev_groups.iter().find(|p| p.id == g.id).is_none_or(|p| {
                                        g.layout.leaf_count() > p.layout.leaf_count()
                                    })
                            })
                        })
                        .or_else(|| {
                            c.remote_tab_groups.iter().find(|g| {
                                prev_groups
                                    .iter()
                                    .find(|p| p.id == g.id)
                                    .is_none_or(|p| p.layout != g.layout)
                            })
                        })
                        .or_else(|| {
                            active_remote_buf_id.and_then(|bid| {
                                c.remote_tab_groups
                                    .iter()
                                    .find(|g| g.layout.find_buffer_pane(bid).is_some())
                            })
                        })
                        .or_else(|| c.remote_tab_groups.first())?;
                    let prev_group = prev_groups.iter().find(|p| p.id == group.id);
                    let new_pane_id = if let Some(prev) = prev_group {
                        let prev_pane_ids: HashSet<usize> = prev
                            .layout
                            .leaves()
                            .into_iter()
                            .map(|(pid, _)| pid)
                            .collect();
                        group
                            .layout
                            .leaves()
                            .into_iter()
                            .map(|(pid, _)| pid)
                            .find(|pid| !prev_pane_ids.contains(pid))
                            .or(Some(group.selected_pane))
                    } else {
                        Some(group.selected_pane)
                    };
                    Some((group.id, new_pane_id))
                });
            if let Some((gid, focus_pid)) = split_target {
                self.multiplexer_open_remote_tab_group(alias, gid, focus_pid, cx);
                return;
            }
        }

        // If the client is currently viewing a remote tab group for `alias`:
        if let Some((active_alias, active_gid)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
            && active_alias == alias
        {
            if live_ids.contains(&active_gid) {
                let layout_changed = {
                    let prev_layout = prev_groups
                        .iter()
                        .find(|g| g.id == active_gid)
                        .map(|g| &g.layout);
                    let cur_layout = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .and_then(|c| c.remote_tab_groups.iter().find(|g| g.id == active_gid))
                        .map(|g| &g.layout);
                    prev_layout != cur_layout
                };
                if layout_changed {
                    self.multiplexer_open_remote_tab_group(alias, active_gid, None, cx);
                }
            } else {
                // Active remote tab group was closed on the host -> move to another
                // group on the host (if any), else return to local workspace, and
                // drop the stale remote workspace tab.
                let fallback_gid = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .and_then(MultiplexerHostConnection::preferred_tab_group_id);
                let switched = if let Some(next_gid) = fallback_gid {
                    self.multiplexer_open_remote_tab_group(alias, next_gid, None, cx)
                } else {
                    false
                };
                if !switched && let Some(local_id) = self.preferred_local_workspace_id() {
                    self.switch_workspace_tab(local_id, cx);
                }
                if let Some(rm_idx) = self
                    .workspace_tabs
                    .iter()
                    .position(|w| w.host.matches_remote_group(alias, active_gid))
                    && rm_idx != self.active_workspace_idx
                {
                    self.workspace_tabs.remove(rm_idx);
                    if rm_idx < self.active_workspace_idx {
                        self.active_workspace_idx -= 1;
                    }
                }
            }
        } else if let Some(active_buf_id) = self
            .active
            .remote
            .as_deref()
            .filter(|r| r.host_alias == alias)
            .map(|r| r.remote_buf_id)
        {
            // Client is viewing a remote buffer on `alias` in single-pane mode
            // (`RemoteHost`) and the host just gained structured tab groups
            // (a split layout or multiple tab groups).
            let newly_structured_gid = self
                .multiplexer_clients
                .connections
                .get(alias)
                .filter(|c| c.has_structured_tab_groups())
                .and_then(|c| {
                    let g = c
                        .remote_tab_groups
                        .iter()
                        .find(|g| g.layout.find_buffer_pane(active_buf_id).is_some())?;
                    let prev_had_structured = prev_groups.len() > 1
                        || prev_groups.iter().any(|p| p.layout.leaf_count() >= 2);
                    let prev_group = prev_groups.iter().find(|p| p.id == g.id);
                    let prev_leaves = prev_group.map(|p| p.layout.leaf_count()).unwrap_or(1);
                    (!prev_had_structured
                        || prev_group.is_none()
                        || (g.layout.leaf_count() >= 2 && g.layout.leaf_count() > prev_leaves))
                        .then_some(g.id)
                });
            if let Some(gid) = newly_structured_gid {
                self.multiplexer_open_remote_tab_group(alias, gid, None, cx);
            }
        }
    }

    /// Synchronize the active remote text/special buffer's scroll position to
    /// the connected host so scrolling on the client updates the server's view.
    pub(in crate::editor) fn multiplexer_client_sync_active_scroll(&mut self) {
        let Some((alias, buf_id, prev_scroll)) = self
            .active
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id, r.last_sent_scroll))
        else {
            return;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return;
        }
        let lh = f32::from(self.line_height).max(1.0);
        let top_line = (f32::from(self.active.scroll_offset) / lh).max(0.0);
        let h_scroll = (!self.word_wrap).then(|| f32::from(self.h_scroll_offset).max(0.0));
        if let Some((prev_top, prev_h)) = prev_scroll
            && (prev_top - top_line).abs() < 0.001
            && prev_h
                .zip(h_scroll)
                .is_none_or(|(a, b)| (a - b).abs() < 0.5)
            && prev_h.is_some() == h_scroll.is_some()
        {
            return;
        }
        if let Some(r) = self.active.remote.as_deref_mut() {
            r.last_sent_scroll = Some((top_line, h_scroll));
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        let pane_id = tab_group_id.map(|_| self.selected_pane);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id,
                top_line,
                h_scroll,
            });
        }
    }

    /// Synchronize a remote Hex or Grid pane's scroll position to the host.
    pub(in crate::editor) fn multiplexer_client_sync_pane_scroll(&mut self, pane_id: usize) {
        let Some(buf_name) = self.pane(pane_id).map(|p| p.buffer.clone()) else {
            return;
        };
        let Some((alias, buf_id, prev_scroll, top_line, h_scroll)) =
            self.doc_by_name(&buf_name).and_then(|d| {
                let r = d.remote.as_deref()?;
                let (top_line, h_scroll) = if let Some(h) = d.hex.as_deref() {
                    (h.view.top as f32, None)
                } else if let Some(p) = d.prose.as_deref() {
                    (p.view.scroll_y, None)
                } else {
                    let g = d.grid.as_deref()?;
                    (g.view.scroll_y as f32, Some(g.view.scroll_x as f32))
                };
                Some((
                    r.host_alias.clone(),
                    r.remote_buf_id,
                    r.last_sent_scroll,
                    top_line,
                    h_scroll,
                ))
            })
        else {
            return;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return;
        }
        if let Some((prev_top, prev_h)) = prev_scroll
            && (prev_top - top_line).abs() < 0.001
            && prev_h
                .zip(h_scroll)
                .is_none_or(|(a, b)| (a - b).abs() < 0.5)
            && prev_h.is_some() == h_scroll.is_some()
        {
            return;
        }
        if let Some(doc) =
            self.doc_by_id_mut(self.doc_by_name(&buf_name).map(|d| d.id).unwrap_or(0))
            && let Some(r) = doc.remote.as_deref_mut()
        {
            r.last_sent_scroll = Some((top_line, h_scroll));
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id: tab_group_id.map(|_| pane_id),
                top_line,
                h_scroll,
            });
        }
    }

    /// Forward an `M-x` or keybound Scheme command to the connected remote
    /// host when viewing a remote buffer on a host with `can_eval_commands`.
    /// Returns `true` if forwarded to the server.
    pub(in crate::editor) fn multiplexer_client_eval_command(
        &mut self,
        command: &str,
        args: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some((alias, remote_buf_id)) = self
            .active
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id))
        else {
            return false;
        };
        let can_eval = self
            .multiplexer_clients
            .connections
            .get(&alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_eval_commands
                            && s.capabilities.iter().any(|cap| cap == "tab_groups")
                    })
            });
        if !can_eval {
            return false;
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::EvalCommand {
                command: trimmed.to_string(),
                args,
                buf_id: Some(remote_buf_id),
                tab_group_id,
            });
            cx.notify();
            return true;
        }
        false
    }

    /// True if connected host `alias` advertises `"tab_groups"` and permits edits.
    pub(in crate::editor) fn remote_host_supports_tab_groups(&self, alias: &str) -> bool {
        self.multiplexer_clients
            .connections
            .get(alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_edit
                            && s.capabilities.iter().any(|cap| cap == "tab_groups")
                    })
            })
    }

    /// True if connected host `alias` advertises `"close_tab_group"` and permits edits.
    pub(in crate::editor) fn remote_host_supports_close_tab_group(&self, alias: &str) -> bool {
        self.multiplexer_clients
            .connections
            .get(alias)
            .is_some_and(|c| {
                c.connected
                    && c.session.as_ref().is_some_and(|s| {
                        s.permissions.can_edit
                            && s.capabilities.iter().any(|cap| cap == "close_tab_group")
                    })
            })
    }

    /// Forward a split-pane action to the connected remote host when the active
    /// (or specified) pane displays a remote buffer on a `"tab_groups"`-capable
    /// host. Returns `true` if forwarded to the server.
    pub(in crate::editor) fn multiplexer_client_split_pane(
        &mut self,
        pane_id: Option<usize>,
        axis: SplitAxis,
        ratio: Option<f32>,
        action: Option<&str>,
    ) -> bool {
        let remote_info = pane_id
            .and_then(|pid| self.pane(pid).map(|p| p.buffer.as_str()))
            .and_then(|name| self.doc_by_name(name))
            .unwrap_or(&self.active)
            .remote
            .as_deref()
            .map(|r| (r.host_alias.clone(), r.remote_buf_id));
        let Some((alias, buf_id)) = remote_info else {
            return false;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        let tab_group_id = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == alias.as_str())
            .map(|(_, gid)| gid);
        self.multiplexer_clients
            .pending_split_pane
            .insert(alias.clone(), tab_group_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::SplitPane {
                tab_group_id,
                pane_id: tab_group_id.and(pane_id),
                buf_id: Some(buf_id),
                vertical: axis.is_vertical(),
                ratio,
                action: action.map(str::to_string),
            });
            return true;
        }
        false
    }

    /// Forward a close-pane action to the connected remote host when inside a
    /// materialized remote tab group with multiple panes.
    pub(in crate::editor) fn multiplexer_client_close_pane(&mut self, pane_id: usize) -> bool {
        let Some((alias, gid)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        else {
            return false;
        };
        if self.layout.leaves().len() < 2 || !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::ClosePane {
                tab_group_id: Some(gid),
                pane_id,
            });
            return true;
        }
        false
    }

    /// Forward a new-tab-group request (`+` button or `+` hold-click menu) to
    /// the connected remote host when viewing a remote buffer. Returns `true`
    /// if forwarded to the server.
    pub(in crate::editor) fn multiplexer_client_new_tab_group(
        &mut self,
        action: &NewBufferMenuAction,
        dir: Option<&Path>,
    ) -> bool {
        let Some(alias) = self.active.remote.as_deref().map(|r| r.host_alias.clone()) else {
            return false;
        };
        if !self.remote_host_supports_tab_groups(&alias) {
            return false;
        }
        let (act, arg) = match action {
            NewBufferMenuAction::Terminal => ("terminal".to_string(), None),
            NewBufferMenuAction::NewEmptyBuffer => ("empty".to_string(), None),
            NewBufferMenuAction::NewGridBuffer => ("grid".to_string(), None),
            NewBufferMenuAction::NewProseBuffer => ("prose".to_string(), None),
            NewBufferMenuAction::Scratch => ("scratch".to_string(), None),
            NewBufferMenuAction::Welcome => ("welcome".to_string(), None),
            NewBufferMenuAction::TermProgram(prog) => ("program".to_string(), Some(prog.clone())),
            NewBufferMenuAction::Command { name, .. } => {
                ("command".to_string(), Some(name.clone()))
            }
        };
        self.multiplexer_clients
            .pending_new_tab_group
            .insert(alias.clone());
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::NewTabGroup {
                action: Some(act),
                arg,
                directory: dir.map(|p| p.to_string_lossy().into_owned()),
            });
            return true;
        }
        false
    }

    /// If connected host `alias` advertises structured tab groups and
    /// `remote_name` is displayed in one of them, switch into that remote tab
    /// group and focus its pane. Returns `true` when handled.
    pub(in crate::editor) fn multiplexer_open_remote_buffer_in_structured_group(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let group_hit = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected && c.has_structured_tab_groups())
            .and_then(|c| {
                let bid = c
                    .remote_buffers
                    .iter()
                    .find(|b| b.name == remote_name)
                    .map(|b| b.buf_id)?;
                let cur_gid = self
                    .active_remote_tab_group()
                    .filter(|(a, _)| *a == alias)
                    .map(|(_, g)| g);
                // Prefer the currently active remote tab group if it contains
                // this buffer, else the host's active group, else first match.
                if let Some(gid) = cur_gid
                    && let Some(pid) = c
                        .remote_tab_groups
                        .iter()
                        .find(|g| g.id == gid)
                        .and_then(|g| g.layout.find_buffer_pane(bid))
                {
                    return Some((gid, pid));
                }
                c.remote_tab_groups
                    .iter()
                    .filter_map(|g| g.layout.find_buffer_pane(bid).map(|pid| (g, pid)))
                    .min_by_key(|(g, _)| !g.active)
                    .map(|(g, pid)| (g.id, pid))
            });
        group_hit.is_some_and(|(group_id, pane_id)| {
            self.multiplexer_open_remote_tab_group(alias, group_id, Some(pane_id), cx)
        })
    }

    /// Open (or switch to) a remote buffer `remote_name` on connected host `alias`.
    /// When the host has structured tab groups and `remote_name` belongs to one
    /// of them, activates that remote tab group (preserving its split-pane
    /// layout) and focuses the pane displaying `remote_name`. Otherwise opens
    /// the buffer inside a dedicated [`WorkspaceHost::RemoteHost`] workspace tab
    /// for `alias` so local workspace tabs and split panes are never overwritten.
    pub(crate) fn multiplexer_open_remote_buffer(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.suppress_tab_group_shift {
            if self.multiplexer_open_remote_buffer_in_structured_group(alias, remote_name, cx) {
                return;
            }
            let Some((handle, connected, summary)) = self
                .multiplexer_clients
                .connections
                .get(alias)
                .and_then(|conn| {
                    let s = conn
                        .remote_buffers
                        .iter()
                        .find(|b| b.name == remote_name)?
                        .clone();
                    Some((conn.handle.clone(), conn.connected, s))
                })
            else {
                if !self.multiplexer_clients.connections.contains_key(alias) {
                    self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
                } else {
                    self.echo(
                        format!("multiplexer: remote buffer '{remote_name}' not found on {alias}"),
                        cx,
                    );
                }
                return;
            };
            let full_name = self.ensure_remote_proxy_doc(alias, &summary, connected, &handle);
            self.switch_to_remote_host_workspace(alias, &full_name, cx);
            self.publish_multiplexer_ui_snapshot();
            cx.notify();
            return;
        }
        self.multiplexer_open_remote_buffer_in_current_pane(alias, remote_name, cx);
    }

    /// Open (or switch to) remote buffer `remote_name` on host `alias` inside
    /// the currently selected pane without shifting to a remote tab group.
    pub(crate) fn multiplexer_open_remote_buffer_in_current_pane(
        &mut self,
        alias: &str,
        remote_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        let Some(summary) = conn
            .remote_buffers
            .iter()
            .find(|b| b.name == remote_name)
            .cloned()
        else {
            self.echo(
                format!("multiplexer: remote buffer '{remote_name}' not found on {alias}"),
                cx,
            );
            return;
        };
        let full_name = remote_buffer_name(alias, &summary.name);

        // If already open locally, just switch to it!
        if self.active.name == full_name || self.inactive.iter().any(|d| d.name == full_name) {
            self.switch_to_buffer_in_current_pane(&full_name, true, cx);
            return;
        }

        let handle = conn.handle.clone();
        let connected = conn.connected;
        let full_name = self.ensure_remote_proxy_doc(alias, &summary, connected, &handle);
        self.switch_to_buffer_in_current_pane(&full_name, true, cx);
        self.publish_multiplexer_ui_snapshot();
        cx.notify();
    }

    /// Request a rename of remote buffer `buf_id` on connected host `alias`.
    pub(crate) fn multiplexer_rename_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        new_name: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            self.echo("Empty buffer name", cx);
            return;
        }
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::RenameBuffer {
            buf_id,
            name: trimmed.to_string(),
        });
        self.echo(format!("multiplexer: renaming buffer on {alias}…"), cx);
    }

    /// Request a save of remote buffer `buf_id` on connected host `alias`.
    pub(crate) fn multiplexer_save_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::SaveBuffer { buf_id });
        self.echo(format!("multiplexer: saving buffer on {alias}…"), cx);
    }

    /// Kill remote buffer `buf_id` on connected host `alias` and close any local
    /// proxy buffer mirroring it.
    pub(crate) fn multiplexer_kill_remote_buffer(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        full_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = self
            .multiplexer_clients
            .connections
            .get(alias)
            .filter(|c| c.connected)
        else {
            self.echo(format!("multiplexer: host '{alias}' is not connected"), cx);
            return;
        };
        conn.handle.send(ClientMsg::KillBuffer { buf_id });
        if self.has_buffer(full_name) {
            self.kill_buffer_named(full_name, cx);
        }
        self.echo(format!("multiplexer: killed {full_name} on host"), cx);
    }

    // ── Local -> Remote forwarding hooks ────────────────────────────────────
}
