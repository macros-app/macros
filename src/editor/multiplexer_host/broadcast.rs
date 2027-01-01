//! Host-to-client live broadcast callbacks on [`Editor`].

use super::*;

impl Editor {
    /// Record and broadcast a host-originated text edit (no-op when multiplexer is off
    /// or when applying an inbound remote edit).
    pub(in crate::editor) fn multiplexer_host_on_text_edit(
        &self,
        buf_id: BufferId,
        start: usize,
        old_end: usize,
        removed: &str,
        inserted: &str,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let mut sync = host.sync.lock().unwrap();
        if sync.suppress_host_broadcast || !sync.is_buffer_allowed(doc) {
            return;
        }
        let fwd = ByteEdit::new(start, old_end, inserted);
        let inv = ByteEdit::new(start, start + inserted.len(), removed);
        let rev = sync
            .buf_state(buf_id)
            .rev_log
            .push(HOST_CLIENT_ID, vec![fwd.clone()], vec![inv]);
        let prose_dec = if doc.prose.is_some() || is_prose_major_mode(doc.modes.major()) {
            let dec = self.build_decorations(doc, &mut sync);
            let st = sync.buf_state(buf_id);
            if dec.prose_images != st.last_prose_images {
                st.last_prose_images = dec.prose_images.clone();
                Some(dec)
            } else {
                None
            }
        } else {
            None
        };
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: HOST_CLIENT_ID,
                ack_client_op: None,
                edits: vec![fwd],
            },
        );
        if let Some(dec) = prose_dec {
            host.hub.broadcast_to_subscribers(
                buf_id,
                ServerMsg::DecorationsDelta {
                    buf_id,
                    rev,
                    decorations: Box::new(dec),
                },
            );
        }
    }

    /// Broadcast a full text + decorations replacement (e.g., `render_buffer_quiet`,
    /// `revert_buffer`) to subscribed clients.
    pub(in crate::editor) fn multiplexer_host_on_doc_replaced(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let (rev, msg) = {
            let mut sync = host.sync.lock().unwrap();
            if sync.suppress_host_broadcast || !sync.is_buffer_allowed(doc) {
                return;
            }
            let text = doc.buffer.full_text();
            let rev = sync
                .buf_state(buf_id)
                .rev_log
                .push_full_replace(HOST_CLIENT_ID);
            let meta = build_text_meta(doc);
            let dec = self.build_decorations(doc, &mut sync);
            (
                rev,
                ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text,
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                },
            )
        };
        let _ = rev;
        host.hub.broadcast_to_subscribers(buf_id, msg);
        self.multiplexer_host_broadcast_highlights(buf_id);
    }

    /// Broadcast fresh tree-sitter syntax highlight spans for `buf_id` only to
    /// subscribed clients that advertised `"syntax_highlights"` during `Hello`.
    /// Fast-paths immediately with zero tree-sitter work when none are subscribed.
    pub(in crate::editor) fn multiplexer_host_broadcast_highlights(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        if !host.hub.has_syntax_highlight_subscribers(buf_id) {
            return;
        }
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let rev = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            sync.current_rev(buf_id)
        };
        let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
        let msg = build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end);
        host.hub.broadcast_syntax_highlights(buf_id, msg);
    }

    /// Broadcast ONLY `ServerMsg::BufferUpdated { summary }` for `buf_name` so
    /// connected clients see updated `command_running` / `has_unread` badges
    /// without firing a user-facing `ServerMsg::TermNotification`.
    pub(in crate::editor) fn multiplexer_host_sync_buffer_summary(&self, buf_name: &str) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_name(buf_name) else {
            return;
        };
        let summary = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let rev = sync.current_rev(doc.id);
            self.multiplexer_summary_of(doc, rev)
        };
        host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
    }

    /// Broadcast an actionable terminal notification (explicit `OSC 9`/`777`/`99`,
    /// long-running command completion, or explicit AI agent completion/bell) to
    /// `"term_notifications"`-capable clients, and update `BufferSummary` badges
    /// (`command_running`, `has_unread`) for all connected clients.
    pub(in crate::editor) fn multiplexer_host_on_term_notification(
        &self,
        buf_name: &str,
        payload: TermNotificationPayload,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_name(buf_name) else {
            return;
        };
        let (buf_id, summary) = {
            let sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let rev = sync.current_rev(doc.id);
            (doc.id, self.multiplexer_summary_of(doc, rev))
        };
        host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        if host.hub.has_term_notification_subscribers() {
            host.hub
                .broadcast_term_notification(ServerMsg::TermNotification {
                    buf_id,
                    title: payload.title,
                    body: payload.body,
                    exit_code: payload.exit_code,
                    bell: payload.bell,
                    command_running: payload.command_running,
                    kind: Some(payload.kind),
                    notif_id: payload.notif_id,
                    duration_ms: payload.duration_ms,
                    urgency: payload.urgency,
                });
        }
    }

    /// Broadcast the updated host theme palette to all connected clients that
    /// advertised `"theme"` during `Hello`. Fast-paths immediately when none
    /// are connected.
    pub(in crate::editor) fn multiplexer_host_on_theme_changed(&self, cx: &gpui::App) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        if !host.hub.has_theme_subscribers() {
            return;
        }
        let palette = cx.global::<crate::theme::Theme>().to_wire_palette();
        {
            let mut sync = host.sync.lock().unwrap();
            if sync.last_broadcast_theme.as_ref() == Some(&palette) {
                return;
            }
            sync.last_broadcast_theme = Some(palette.clone());
        }
        host.hub.broadcast_theme(palette);
    }

    /// Broadcast updated decorations/overlays for `buf_id`.
    #[allow(dead_code)]
    pub(in crate::editor) fn multiplexer_host_on_decorations_changed(&self, buf_id: BufferId) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let mut sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let rev = sync.current_rev(buf_id);
        let dec = self.build_decorations(doc, &mut sync);
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::DecorationsDelta {
                buf_id,
                rev,
                decorations: Box::new(dec),
            },
        );
    }

    /// Broadcast throttled terminal row diffs when terminal `term_id` wakes up.
    /// Schedules a one-shot trailing flush if throttled so burst tails (e.g.
    /// shell prompts) are never dropped!
    pub(in crate::editor) fn multiplexer_host_on_terminal_wakeup(
        &mut self,
        term_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(term) = self.terminals.get(&term_id) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&term.buffer_name) else {
            return;
        };
        let buf_id = doc.id;
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();
        let mut sync = sync_arc.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let now = Instant::now();
        let state = sync.buf_state(buf_id);
        if let Some(last) = state.last_term_push
            && now.duration_since(last) < TERM_THROTTLE
            && !term.exited
        {
            if !state.term_flush_pending {
                state.term_flush_pending = true;
                let wait = TERM_THROTTLE.saturating_sub(now.duration_since(last));
                drop(sync);
                cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = weak.update(cx, |ed, cx| {
                        if let Some(h) = &ed.multiplexer_host {
                            h.sync.lock().unwrap().buf_state(buf_id).term_flush_pending = false;
                        }
                        ed.multiplexer_host_on_terminal_wakeup(term_id, cx);
                    });
                })
                .detach();
            }
            return;
        }
        state.term_flush_pending = false;
        let mut new_blobs: HashMap<String, Vec<u8>> = HashMap::new();
        let wire_snap = snapshot_terminal(term, &mut new_blobs);
        let delta = state.term_delta.diff_snapshot(wire_snap);
        state.last_term_push = Some(now);
        let rev = state.rev_log.push(HOST_CLIENT_ID, vec![], vec![]);
        if !new_blobs.is_empty() {
            if sync.blobs.len() + new_blobs.len() > 128 {
                sync.blobs.clear();
            }
            sync.blobs.extend(new_blobs);
        }
        let title = if term.title.is_empty() {
            None
        } else {
            Some(term.title.clone())
        };
        let exited = term.exited;
        drop(sync);
        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TermOutput {
                buf_id,
                rev,
                title,
                exited,
                delta,
            },
        );
    }

    /// Forward an OSC 52 clipboard write emitted by local terminal `term_id` to
    /// all subscribed remote multiplexer clients.
    pub(in crate::editor) fn multiplexer_host_on_terminal_clipboard(
        &self,
        term_id: u64,
        selection: &str,
        text: &str,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(term) = self.terminals.get(&term_id) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&term.buffer_name) else {
            return;
        };
        let sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return;
        }
        let buf_id = doc.id;
        drop(sync);
        host.hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TermClipboard {
                buf_id,
                selection: selection.to_string(),
                text: text.to_string(),
            },
        );
    }

    /// Broadcast buffer creation/update/removal to all connected clients.
    pub(in crate::editor) fn multiplexer_host_on_buffer_added(&self, buf_id: BufferId) {
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.sync.lock().unwrap().announced_buffers.insert(buf_id);
            host.hub.broadcast_all(ServerMsg::BufferAdded { summary });
            self.multiplexer_host_on_tab_groups_changed();
        }
    }

    pub(in crate::editor) fn multiplexer_host_on_buffer_updated(&self, buf_id: BufferId) {
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
    }

    pub(in crate::editor) fn multiplexer_host_on_buffer_removed(&self, buf_id: BufferId) {
        if let Some(host) = &self.multiplexer_host {
            {
                let mut sync = host.sync.lock().unwrap();
                sync.buffers.remove(&buf_id);
                sync.announced_buffers.remove(&buf_id);
            }
            host.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
            self.multiplexer_host_on_tab_groups_changed();
        }
    }

    /// Broadcast updated workspace tab groups to `"tab_groups"`-capable clients
    /// whenever the host's tab groups or split-pane layouts actually changed.
    pub(in crate::editor) fn multiplexer_host_on_tab_groups_changed(&self) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let tab_groups = self.multiplexer_list_tab_groups();
        let mut missing_bufs: Vec<BufferId> = Vec::new();
        {
            let mut sync = host.sync.lock().unwrap();
            if sync.suppress_host_broadcast {
                return;
            }
            for g in &tab_groups {
                for (_, buf_id) in g.layout.leaves() {
                    if sync.announced_buffers.insert(buf_id) {
                        missing_bufs.push(buf_id);
                    }
                }
            }
            if missing_bufs.is_empty()
                && sync.last_broadcast_tab_groups.as_ref() == Some(&tab_groups)
            {
                return;
            }
            sync.last_broadcast_tab_groups = Some(tab_groups.clone());
        }
        for buf_id in missing_bufs {
            if let Some(summary) = self.multiplexer_summary_for_id(buf_id) {
                host.hub.broadcast_all(ServerMsg::BufferAdded { summary });
            }
        }
        host.hub.broadcast_tab_groups(tab_groups);
    }

    pub(in crate::editor) fn doc_by_name(&self, name: &str) -> Option<&Document> {
        if self.active.name == name {
            Some(&self.active)
        } else {
            self.inactive.iter().find(|d| d.name == name)
        }
    }

    // ── Foreground request dispatcher ───────────────────────────────────────
}
