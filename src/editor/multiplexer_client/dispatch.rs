//! Inbound multiplexer client event loop, `ServerMsg` dispatch, decorations, blob cache, and grid updates.

use super::*;

impl Editor {
    pub(super) fn handle_multiplexer_client_event(
        &mut self,
        ev: MultiplexerClientUiEvent,
        cx: &mut Context<Self>,
    ) {
        match ev {
            MultiplexerClientUiEvent::PairComplete {
                alias,
                url,
                token,
                pinned_fingerprint,
                host_name,
            } => {
                self.echo(
                    format!("multiplexer: paired with {host_name} as '{alias}'"),
                    cx,
                );
                let token_opt = (!token.is_empty()).then_some(token);
                let auto_focus = self.multiplexer_clients.auto_focus_on_attach;
                let focus_alias = alias.clone();
                self.multiplexer_connect(alias, url, token_opt, pinned_fingerprint, true, cx);
                if auto_focus {
                    self.multiplexer_set_focused_host(Some(focus_alias), cx);
                }
            }
            MultiplexerClientUiEvent::PairFailed { reason } => {
                self.multiplexer_clients.auto_focus_on_attach = false;
                self.echo(format!("multiplexer: pairing failed: {reason}"), cx);
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            MultiplexerClientUiEvent::BlobReady { sha256, path } => {
                self.multiplexer_clients.pending_blobs.remove(&sha256);
                self.ensure_remote_image_decoded(path, cx);
                cx.notify();
            }
            MultiplexerClientUiEvent::BlobFailed { sha256 } => {
                self.multiplexer_clients.pending_blobs.remove(&sha256);
            }
            MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs,
            } => {
                if !remote_paths.is_empty() {
                    let still_running = self
                        .multiplexer_clients
                        .remote_terminals
                        .get(&term_id)
                        .is_some_and(|rt| !rt.exited);
                    if still_running {
                        let formatted = format_terminal_drop_paths(&remote_paths);
                        self.multiplexer_client_send_term_paste(term_id, formatted);
                        let mut msg = if remote_paths.len() == 1 {
                            let name = std::path::Path::new(&remote_paths[0])
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| remote_paths[0].clone());
                            format!("Uploaded {name} to {host_alias}")
                        } else {
                            format!("Uploaded {} files to {host_alias}", remote_paths.len())
                        };
                        if skipped_dirs > 0 {
                            msg.push_str(&format!(
                                " (skipped {skipped_dirs} {})",
                                if skipped_dirs == 1 {
                                    "folder"
                                } else {
                                    "folders"
                                }
                            ));
                        }
                        if !errors.is_empty() {
                            msg.push_str(&format!(" ({} failed: {})", errors.len(), errors[0]));
                        }
                        self.echo(msg, cx);
                    } else {
                        self.echo(
                            format!("Uploaded to {host_alias}, but remote terminal exited"),
                            cx,
                        );
                    }
                    cx.notify();
                } else if !errors.is_empty() {
                    self.echo(format!("multiplexer upload failed: {}", errors[0]), cx);
                }
            }
            MultiplexerClientUiEvent::ProseImageUploadComplete {
                local_buf_id,
                host_alias,
                anchor,
                uploaded,
                errors,
            } => {
                if !uploaded.is_empty() {
                    let mut to_decode = Vec::new();
                    let srcs: Vec<String> =
                        uploaded.iter().map(|u| u.markdown_src.clone()).collect();
                    if let Some(doc) = self.doc_by_id_mut(local_buf_id) {
                        for u in &uploaded {
                            if let Some(blob_path) = u.cached_blob_path.clone() {
                                doc.prose_remote_blobs
                                    .insert(u.markdown_src.clone(), blob_path.clone());
                                to_decode.push(blob_path);
                            }
                        }
                    }
                    for p in to_decode {
                        self.ensure_remote_image_decoded(p, cx);
                    }
                    if self.active.id == local_buf_id && self.is_prose() && !self.active.read_only {
                        self.prose_insert_formatted_images(&srcs, anchor, cx);
                    } else if let Some(target_name) = self
                        .doc_by_id(local_buf_id)
                        .filter(|d| d.prose.is_some() && !d.read_only)
                        .map(|d| d.name.clone())
                    {
                        let prev = self.active.name.clone();
                        self.switch_to_buffer(&target_name, cx);
                        self.prose_insert_formatted_images(&srcs, anchor, cx);
                        self.switch_to_buffer(&prev, cx);
                    }
                    let any_staged = uploaded.iter().any(|u| u.staged);
                    let mut msg = if uploaded.len() == 1 {
                        if uploaded[0].staged {
                            format!(
                                "Uploaded {} to {host_alias} (staged; will move to assets/ on save)",
                                uploaded[0].filename
                            )
                        } else {
                            format!(
                                "Uploaded {} -> {} on {host_alias}",
                                uploaded[0].filename, uploaded[0].markdown_src
                            )
                        }
                    } else if any_staged {
                        format!(
                            "Uploaded {} images to {host_alias} (staged; will move to assets/ on save)",
                            uploaded.len()
                        )
                    } else {
                        format!("Uploaded {} images to {host_alias}", uploaded.len())
                    };
                    if !errors.is_empty() {
                        msg.push_str(&format!(" ({} failed: {})", errors.len(), errors[0]));
                    }
                    self.echo(msg, cx);
                    cx.notify();
                } else if !errors.is_empty() {
                    self.echo(
                        format!("multiplexer image upload failed: {}", errors[0]),
                        cx,
                    );
                }
            }
            MultiplexerClientUiEvent::Client { conn_id, event } => {
                // Ignore stale events from a replaced/closed connection generation!
                let ev_alias = match &event {
                    MultiplexerClientEvent::Connected { alias, .. }
                    | MultiplexerClientEvent::Reconnecting { alias, .. }
                    | MultiplexerClientEvent::Disconnected { alias, .. }
                    | MultiplexerClientEvent::ServerMsg { alias, .. } => alias.as_str(),
                };
                if self
                    .multiplexer_clients
                    .connections
                    .get(ev_alias)
                    .is_none_or(|c| c.conn_id != conn_id)
                {
                    return;
                }
                match event {
                    MultiplexerClientEvent::Connected { alias, session } => {
                        let session_changed = if let Some(conn) =
                            self.multiplexer_clients.connections.get_mut(&alias)
                        {
                            let changed = conn
                                .last_session_id
                                .as_deref()
                                .is_some_and(|prev| prev != session.session_id);
                            conn.last_session_id = Some(session.session_id.clone());
                            conn.connected = true;
                            conn.last_error = None;
                            conn.session = Some(session);
                            changed
                        } else {
                            false
                        };
                        self.mark_host_docs_disconnected(&alias, false);
                        self.resubscribe_open_docs_for(&alias, session_changed);
                        self.echo(format!("multiplexer: connected to {alias}"), cx);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::Reconnecting {
                        alias,
                        attempt,
                        reason,
                    } => {
                        if let Some(conn) = self.multiplexer_clients.connections.get_mut(&alias) {
                            conn.connected = false;
                            conn.last_error = Some(format!("attempt {attempt}: {reason}"));
                        }
                        self.mark_host_docs_disconnected(&alias, true);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::Disconnected { alias, reason } => {
                        if let Some(conn) = self.multiplexer_clients.connections.get_mut(&alias) {
                            conn.connected = false;
                            conn.last_error = Some(reason);
                        }
                        self.multiplexer_clients
                            .pending_new_tab_group
                            .remove(&alias);
                        self.multiplexer_clients.pending_split_pane.remove(&alias);
                        if self
                            .multiplexer_clients
                            .active_remote_prompt
                            .as_ref()
                            .is_some_and(|(a, _)| a == &alias)
                        {
                            self.multiplexer_clients.active_remote_prompt = None;
                        }
                        if self
                            .multiplexer_clients
                            .active_remote_transient
                            .as_ref()
                            .is_some_and(|(a, _, _)| a == &alias)
                        {
                            self.multiplexer_clients.active_remote_transient = None;
                            self.transient = None;
                        }
                        if self.multiplexer_clients.focused_host.as_deref() == Some(alias.as_str())
                        {
                            self.multiplexer_clients.auto_focus_on_attach = false;
                        }
                        self.mark_host_docs_disconnected(&alias, true);
                        self.multiplexer_ui_changed(cx);
                    }
                    MultiplexerClientEvent::ServerMsg { alias, msg } => {
                        self.handle_remote_server_msg(&alias, msg, cx);
                    }
                }
            }
        }
    }

    pub(in crate::editor) fn handle_remote_server_msg(
        &mut self,
        alias: &str,
        msg: ServerMsg,
        cx: &mut Context<Self>,
    ) {
        match msg {
            msg @ (ServerMsg::BufferList { .. }
            | ServerMsg::TabGroupsUpdated { .. }
            | ServerMsg::SyntaxHighlights { .. }
            | ServerMsg::ThemePalette { .. }
            | ServerMsg::BufferAdded { .. }
            | ServerMsg::BufferRemoved { .. }
            | ServerMsg::BufferUpdated { .. }) => {
                self.handle_remote_buffer_lifecycle_msg(alias, msg, cx);
            }
            msg @ (ServerMsg::TextSnapshot { .. }
            | ServerMsg::Welcome { .. }
            | ServerMsg::TextDelta { .. }
            | ServerMsg::DecorationsDelta { .. }) => {
                self.handle_remote_text_msg(alias, msg, cx);
            }
            msg @ (ServerMsg::TermSnapshot { .. }
            | ServerMsg::TermOutput { .. }
            | ServerMsg::TermClipboard { .. }
            | ServerMsg::TermScrollbackPage { .. }
            | ServerMsg::TermSearchResults { .. }
            | ServerMsg::TermPromptNavResult { .. }
            | ServerMsg::TermLinkResolved { .. }) => {
                self.handle_remote_term_msg(alias, msg, cx);
            }
            msg @ (ServerMsg::GridSnapshot { .. }
            | ServerMsg::GridDelta { .. }
            | ServerMsg::HexSnapshot { .. }
            | ServerMsg::HexDelta { .. }) => {
                self.handle_remote_grid_hex_msg(alias, msg, cx);
            }
            msg => self.handle_remote_ui_msg(alias, msg, cx),
        }
    }

    fn handle_remote_buffer_lifecycle_msg(
        &mut self,
        alias: &str,
        msg: ServerMsg,
        cx: &mut Context<Self>,
    ) {
        match msg {
            ServerMsg::BufferList {
                buffers,
                tab_groups,
            } => {
                let auto_attach = self.multiplexer_clients.auto_focus_on_attach
                    && self.multiplexer_clients.focused_host.as_deref() == Some(alias);
                if auto_attach {
                    self.multiplexer_clients.auto_focus_on_attach = false;
                }
                let first_to_open = if auto_attach {
                    buffers
                        .iter()
                        .find(|b| !b.name.starts_with('*'))
                        .or_else(|| buffers.first())
                        .map(|b| b.name.clone())
                } else {
                    None
                };
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers = buffers;
                }
                self.apply_remote_tab_groups_update(alias, tab_groups, cx);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                if auto_attach {
                    let structured_gid = self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .filter(|c| c.has_structured_tab_groups())
                        .and_then(MultiplexerHostConnection::preferred_tab_group_id);
                    let opened_group = structured_gid.is_some_and(|gid| {
                        self.multiplexer_open_remote_tab_group(alias, gid, None, cx)
                    });
                    if !opened_group && let Some(name) = first_to_open {
                        self.multiplexer_open_remote_buffer(alias, &name, cx);
                    }
                }
            }
            ServerMsg::TabGroupsUpdated { tab_groups } => {
                self.apply_remote_tab_groups_update(alias, tab_groups, cx);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            // Desktop Macros clients highlight/theme locally and don't issue mobile
            // command/directory/notification queries; ignore if sent.
            ServerMsg::SyntaxHighlights { .. }
            | ServerMsg::ThemePalette { .. }
            | ServerMsg::TermNotification { .. }
            | ServerMsg::DirectoryListing { .. }
            | ServerMsg::CommandList { .. } => {}
            ServerMsg::BufferAdded { summary } => {
                let mut open_name = {
                    let pending = self.multiplexer_clients.pending_open_files.get_mut(alias);
                    if let Some(list) = pending {
                        let matched_idx = list.iter().position(|want| {
                            summary.path.as_deref() == Some(want.as_str())
                                || summary.name == *want
                                || want
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .is_some_and(|base| base == summary.name)
                        });
                        if let Some(idx) = matched_idx {
                            list.remove(idx);
                            Some(summary.name.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if open_name.is_none()
                    && summary.kind == BufferKind::Terminal
                    && let Some(cnt) = self
                        .multiplexer_clients
                        .pending_spawn_terminals
                        .get_mut(alias)
                    && *cnt > 0
                {
                    *cnt -= 1;
                    open_name = Some(summary.name.clone());
                }
                let mut force_resubscribe_buf_id: Option<BufferId> = None;
                if open_name.is_none()
                    && summary.name == "*magit*"
                    && self.multiplexer_clients.pending_open_magit.remove(alias)
                {
                    let full_name = remote_buffer_name(alias, &summary.name);
                    let already_open = self.active.name == full_name
                        || self.inactive.iter().any(|d| d.name == full_name);
                    if already_open {
                        for doc in self.docs_mut() {
                            if doc.name == full_name
                                && let Some(r) = doc.remote.as_deref_mut()
                            {
                                r.remote_buf_id = summary.buf_id;
                                r.rev = summary.rev;
                                r.disconnected = false;
                            }
                        }
                        force_resubscribe_buf_id = Some(summary.buf_id);
                    }
                    open_name = Some(summary.name.clone());
                }
                let added_buf_id = summary.buf_id;
                let added_full_name = remote_buffer_name(alias, &summary.name);
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers.retain(|b| b.buf_id != summary.buf_id);
                    conn.remote_buffers.push(summary);
                }
                // If the active remote tab group references this newly announced
                // buffer but wasn't showing it yet (e.g. `TabGroupsUpdated` raced
                // ahead of `BufferAdded`), refresh its layout now.
                if let Some((active_alias, active_gid)) = self
                    .active_remote_tab_group()
                    .map(|(a, g)| (a.to_string(), g))
                    && active_alias == alias
                    && !self.panes.iter().any(|p| p.buffer == added_full_name)
                    && self
                        .multiplexer_clients
                        .connections
                        .get(alias)
                        .and_then(|c| c.remote_tab_groups.iter().find(|g| g.id == active_gid))
                        .is_some_and(|g| g.layout.find_buffer_pane(added_buf_id).is_some())
                {
                    self.multiplexer_open_remote_tab_group(alias, active_gid, None, cx);
                }
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                if let Some(name) = open_name {
                    self.multiplexer_open_remote_buffer(alias, &name, cx);
                }
                if let Some(buf_id) = force_resubscribe_buf_id
                    && let Some(conn) = self.multiplexer_clients.connections.get(alias)
                {
                    conn.handle.send(ClientMsg::Subscribe {
                        buf_id,
                        last_seen_rev: None,
                        viewport: None,
                    });
                }
            }
            ServerMsg::BufferRemoved { buf_id } => {
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.remote_buffers.retain(|b| b.buf_id != buf_id);
                }
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.disconnected = true;
                    r.remote_peers.clear();
                }
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
            }
            ServerMsg::BufferUpdated { summary } => {
                let full_new = remote_buffer_name(alias, &summary.name);
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    if let Some(b) = conn
                        .remote_buffers
                        .iter_mut()
                        .find(|b| b.buf_id == summary.buf_id)
                    {
                        *b = summary.clone();
                    } else {
                        conn.remote_buffers.push(summary.clone());
                    }
                }
                let renamed = if let Some(doc) = self.remote_doc_mut(alias, summary.buf_id) {
                    let old_name = std::mem::replace(&mut doc.name, full_new.clone());
                    doc.modified = summary.modified;
                    doc.read_only = summary.read_only || summary.kind == BufferKind::Special;
                    if summary.kind == BufferKind::Text {
                        sync_remote_prose_mode(doc, &summary.major_mode);
                    }
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.remote_name = summary.name;
                    }
                    (old_name != full_new).then_some(old_name)
                } else {
                    None
                };
                if let Some(old_name) = renamed {
                    self.rename_pane_buffers(&old_name, &full_new);
                    for rt in self.multiplexer_clients.remote_terminals.values_mut() {
                        if rt.buffer_name == old_name {
                            rt.buffer_name = full_new.clone();
                        }
                    }
                }
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
            }
            _ => {}
        }
    }

    fn handle_remote_text_msg(&mut self, alias: &str, msg: ServerMsg, cx: &mut Context<Self>) {
        match msg {
            ServerMsg::TextSnapshot {
                buf_id,
                rev,
                text,
                meta,
                decorations,
            } => {
                let is_active = self.is_remote_doc_active(alias, buf_id);
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.suppress_send = true;
                        r.rev = rev;
                        r.inflight = None;
                        r.pending.clear();
                        r.disconnected = false;
                    }
                    let old_len = doc.buffer.len();
                    doc.buffer.replace(0..old_len, &text);
                    doc.reset_undo();
                    let clamped = doc.selected_range.end.min(doc.buffer.len());
                    doc.selected_range = clamped..clamped;
                    doc.modified = meta.modified;
                    doc.read_only = meta.read_only || meta.special_mode.is_some();
                    doc.special = meta.special_mode.clone();
                    if meta.special_mode.is_none() && doc.highlighter.is_none() {
                        let hint = meta.path.as_deref().unwrap_or(&meta.name);
                        attach_remote_language(doc, hint);
                    } else if let Some(h) = doc.highlighter.as_mut() {
                        h.set_text(doc.buffer.rope());
                    }
                    if meta.special_mode.is_none() {
                        sync_remote_prose_mode(doc, &meta.major_mode);
                    }
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.suppress_send = false;
                    }
                }
                self.apply_remote_decorations(alias, buf_id, *decorations, cx);
                if is_active {
                    self.lines.clear();
                    if let Some(path) = meta.path.as_deref()
                        && let Some(goto) = self
                            .multiplexer_clients
                            .pending_remote_gotos
                            .remove(&(alias.to_string(), path.to_string()))
                    {
                        self.goto_line_column(goto, cx);
                    }
                }
                cx.notify();
            }
            ServerMsg::Welcome { client_id, .. } => {
                if let Some(conn) = self.multiplexer_clients.connections.get_mut(alias) {
                    conn.client_id = client_id;
                }
            }
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client,
                ack_client_op,
                edits,
            } => {
                let my_client_id = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .map(|c| c.client_id)
                    .unwrap_or(1);
                let is_active = self.is_remote_doc_active(alias, buf_id);
                let mut flush_pending: Option<Vec<ByteEdit>> = None;
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    let to_apply: Vec<ByteEdit> = if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        if origin_client == my_client_id
                            && let Some(ack_id) = ack_client_op
                            && r.inflight.as_ref().is_some_and(|(id, _)| *id == ack_id)
                        {
                            // Our single in-flight edit was acknowledged by the host!
                            r.inflight = None;
                            if !r.pending.is_empty() {
                                flush_pending = Some(std::mem::take(&mut r.pending));
                            }
                            Vec::new()
                        } else {
                            // Transform incoming edits against in-flight then queued pending edits
                            // using our assigned `client_id` & `origin_client` for exact Jupiter OT!
                            let mut incoming = edits;
                            if let Some((_, local_edits)) = r.inflight.as_mut() {
                                let (next_local, next_inc) = transform_batch(
                                    local_edits,
                                    &incoming,
                                    my_client_id,
                                    origin_client,
                                );
                                *local_edits = next_local;
                                incoming = next_inc;
                            }
                            if !r.pending.is_empty() {
                                let (next_pending, next_inc) = transform_batch(
                                    &r.pending,
                                    &incoming,
                                    my_client_id,
                                    origin_client,
                                );
                                r.pending = next_pending;
                                incoming = next_inc;
                            }
                            incoming
                        }
                    } else {
                        edits
                    };

                    if !to_apply.is_empty() {
                        if let Some(r) = doc.remote.as_deref_mut() {
                            r.suppress_send = true;
                        }
                        let mut pt = doc.selected_range.end;
                        for edit in &to_apply {
                            let len = doc.buffer.len();
                            let start = doc.buffer.snap(edit.start.min(len));
                            let end = doc.buffer.snap(edit.end.min(len)).max(start);
                            let positions = doc.highlighter.is_some().then(|| {
                                (
                                    start,
                                    end,
                                    doc.buffer.point_at(start),
                                    doc.buffer.point_at(end),
                                )
                            });
                            let removed_newlines = doc.buffer.line_index_at_byte(end)
                                - doc.buffer.line_index_at_byte(start);
                            doc.buffer.replace(start..end, &edit.text);
                            let line_delta = edit.text.matches('\n').count() as isize
                                - removed_newlines as isize;
                            let start_line = doc.buffer.byte_to_position(start).0;
                            doc.overlays.adjust_for_edit(
                                start,
                                end,
                                edit.text.len(),
                                line_delta,
                                start_line,
                                false,
                            );
                            if let Some((start_byte, old_end_byte, start_point, old_end_point)) =
                                positions
                            {
                                let new_end_byte = start_byte + edit.text.len();
                                let new_end_point = doc.buffer.point_at(new_end_byte);
                                if let Some(h) = doc.highlighter.as_mut() {
                                    h.apply_edit(&highlights::highlight::Edit {
                                        start_byte,
                                        old_end_byte,
                                        new_end_byte,
                                        start_point,
                                        old_end_point,
                                        new_end_point,
                                    });
                                    h.reparse(doc.buffer.rope());
                                }
                            }
                            pt = transform_pos(pt, edit, true).min(doc.buffer.len());
                        }
                        doc.selected_range = pt..pt;
                        if let Some(r) = doc.remote.as_deref_mut() {
                            r.suppress_send = false;
                        }
                    }
                }
                if let Some(pending_edits) = flush_pending {
                    let next_op_id = self.multiplexer_clients.alloc_op_id();
                    if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                        && let Some(r) = doc.remote.as_deref_mut()
                    {
                        r.inflight = Some((next_op_id, pending_edits.clone()));
                    }
                    if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                        conn.handle.send(ClientMsg::TextEdit {
                            buf_id,
                            base_rev: rev,
                            client_op_id: next_op_id,
                            edits: pending_edits,
                        });
                    }
                } else {
                    let all_acked = self
                        .remote_doc_mut(alias, buf_id)
                        .and_then(|d| d.remote.as_deref())
                        .is_some_and(|r| r.inflight.is_none() && r.pending.is_empty());
                    if all_acked
                        && let Some(path) = self
                            .multiplexer_clients
                            .pending_save_as
                            .remove(&(alias.to_string(), buf_id))
                        && let Some(conn) = self.multiplexer_clients.connections.get(alias)
                    {
                        conn.handle.send(ClientMsg::SaveBufferAs { buf_id, path });
                    }
                }
                if is_active {
                    self.lines.clear();
                }
                cx.notify();
            }
            ServerMsg::DecorationsDelta {
                buf_id,
                rev,
                decorations,
            } => {
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.rev = rev;
                }
                self.apply_remote_decorations(alias, buf_id, *decorations, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    fn handle_remote_term_msg(&mut self, alias: &str, msg: ServerMsg, cx: &mut Context<Self>) {
        match msg {
            ServerMsg::TermSnapshot {
                buf_id,
                rev,
                snapshot,
            } => {
                let images_to_fetch = snapshot.images.clone();
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    let doc_id = doc.id;
                    let name = doc.name.clone();
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        r.disconnected = false;
                    }
                    let term_id = REMOTE_TERM_ID_BIT | doc_id;
                    self.multiplexer_clients.remote_terminals.insert(
                        term_id,
                        RemoteTerminalState::new(
                            term_id,
                            name,
                            alias.to_string(),
                            buf_id,
                            snapshot,
                        ),
                    );
                }
                self.fetch_remote_term_images(alias, &images_to_fetch, cx);
                self.publish_multiplexer_ui_snapshot();
                cx.notify();
            }
            ServerMsg::TermOutput {
                buf_id,
                rev,
                title,
                exited,
                delta,
            } => {
                let doc_id = self.remote_doc_mut(alias, buf_id).map(|doc| {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                    }
                    doc.id
                });
                let mut images_to_fetch = Vec::new();
                let mut cwd_changed = false;
                let mut newly_exited_name: Option<String> = None;
                if let Some(doc_id) = doc_id {
                    let term_id = REMOTE_TERM_ID_BIT | doc_id;
                    if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
                        rt.snapshot.cols = delta.cols;
                        rt.snapshot.rows = delta.rows;
                        rt.snapshot.lines.retain(|r| r.row < delta.rows as usize);
                        for row_data in delta.dirty_rows {
                            let row_idx = row_data.row;
                            if row_idx >= delta.rows as usize {
                                continue;
                            }
                            if let Some(existing) =
                                rt.snapshot.lines.iter_mut().find(|r| r.row == row_idx)
                            {
                                *existing = row_data;
                            } else {
                                rt.snapshot.lines.push(row_data);
                            }
                        }
                        let old_sb = rt.snapshot.scrollback_count;
                        rt.snapshot.cursor_col = delta.cursor_col;
                        rt.snapshot.cursor_row = delta.cursor_row;
                        rt.snapshot.cursor_visible = delta.cursor_visible;
                        rt.snapshot.cursor_shape = delta.cursor_shape;
                        rt.snapshot.modes = delta.modes;
                        rt.snapshot.scrollback_count = delta.scrollback_count;
                        if delta.modes.alternate_screen {
                            rt.display_offset = 0;
                            rt.latest_scroll_req_id = None;
                            rt.scrolled_lines = None;
                            rt.scrolled_prompt_marks.clear();
                        } else if rt.display_offset > 0 {
                            if delta.scrollback_count == 0 {
                                rt.display_offset = 0;
                                rt.latest_scroll_req_id = None;
                                rt.scrolled_lines = None;
                                rt.scrolled_prompt_marks.clear();
                            } else if delta.scrollback_count > old_sb {
                                rt.display_offset = rt
                                    .display_offset
                                    .saturating_add(delta.scrollback_count - old_sb)
                                    .min(delta.scrollback_count);
                            } else if rt.display_offset > delta.scrollback_count {
                                rt.display_offset = delta.scrollback_count;
                            }
                        }
                        if delta.cwd.is_some() && delta.cwd != rt.snapshot.cwd {
                            rt.snapshot.cwd = delta.cwd;
                            cwd_changed = true;
                        }
                        if let Some(marks) = delta.prompt_marks {
                            rt.snapshot.prompt_marks = marks;
                        }
                        if let Some(imgs) = delta.images {
                            images_to_fetch = imgs.clone();
                            rt.snapshot.images = imgs;
                        }
                        if let Some(t) = title {
                            rt.title = t;
                        }
                        if exited && !rt.exited {
                            rt.exited = true;
                            newly_exited_name = Some(rt.buffer_name.clone());
                        }
                    }
                }
                if !images_to_fetch.is_empty() {
                    self.fetch_remote_term_images(alias, &images_to_fetch, cx);
                }
                if cwd_changed {
                    self.publish_multiplexer_ui_snapshot();
                }
                if let Some(name) = newly_exited_name {
                    self.echo(format!("Terminal {name} exited"), cx);
                    self.run_hook_arg("terminal-exit-hook", &name);
                }
                cx.notify();
            }
            ServerMsg::TermClipboard {
                buf_id: _,
                selection,
                text,
            } => {
                let policy = crate::terminal::parse_clipboard_policy(
                    cx.global::<crate::settings::Settings>()
                        .terminal_clipboard_policy(),
                );
                if policy != rustty::ClipboardPolicy::Deny
                    && (selection.is_empty() || selection.contains('c'))
                    && text.len() <= 4 * 1024 * 1024
                {
                    self.set_clipboard(&text, cx);
                }
            }
            ServerMsg::TermScrollbackPage {
                buf_id: _,
                req_id,
                display_offset,
                scrollback_count,
                lines,
                prompt_marks,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_scrolls
                    .remove(&req_id)
                    && let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id)
                {
                    rt.snapshot.scrollback_count =
                        rt.snapshot.scrollback_count.max(scrollback_count);
                    let matches_req = match rt.latest_scroll_req_id {
                        Some(latest) => latest == req_id,
                        None => rt.display_offset == display_offset,
                    };
                    if matches_req {
                        if display_offset == 0 {
                            rt.display_offset = 0;
                            rt.scrolled_lines = None;
                            rt.scrolled_prompt_marks.clear();
                        } else {
                            let growth = rt
                                .snapshot
                                .scrollback_count
                                .saturating_sub(scrollback_count);
                            rt.display_offset = display_offset
                                .saturating_add(growth)
                                .min(rt.snapshot.scrollback_count);
                            rt.scrolled_lines = Some(lines);
                            rt.scrolled_prompt_marks = prompt_marks;
                        }
                    }
                    cx.notify();
                }
            }
            ServerMsg::TermSearchResults {
                buf_id: _,
                req_id,
                scrollback_count,
                matches,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_searches
                    .remove(&req_id)
                {
                    if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
                        rt.snapshot.scrollback_count = scrollback_count;
                    }
                    if let Some(st) = self.terminal_search.as_mut()
                        && st.term_id == term_id
                    {
                        st.matches = matches
                            .into_iter()
                            .map(|m| rustty::SearchMatch {
                                line: m.line,
                                start_col: m.start_col,
                                length: m.length,
                            })
                            .collect();
                        if st.matches.is_empty() {
                            st.current = None;
                            if let Some(mb) = self.minibuffer.as_mut() {
                                mb.message = "[No matches]".into();
                            }
                        } else {
                            let idx = st.matches.len() - 1;
                            st.current = Some(idx);
                            let target_line = st.matches[idx].line;
                            let target_off = scrollback_count.saturating_sub(target_line);
                            if let Some(mb) = self.minibuffer.as_mut() {
                                mb.message = format!("[{}/{}]", idx + 1, st.matches.len());
                            }
                            self.multiplexer_client_set_term_offset(term_id, target_off, cx);
                        }
                        cx.notify();
                    }
                }
            }
            ServerMsg::TermPromptNavResult {
                buf_id: _,
                req_id,
                display_offset,
                output,
                message,
            } => {
                if let Some(term_id) = self
                    .multiplexer_clients
                    .pending_term_prompt_navs
                    .remove(&req_id)
                {
                    if let Some(off) = display_offset {
                        self.multiplexer_client_set_term_offset(term_id, off, cx);
                    } else if let Some(text) = output {
                        let lines = text.lines().count();
                        self.set_clipboard(&text, cx);
                        self.echo(format!("Copied last command output ({lines} lines)"), cx);
                    } else if let Some(msg) = message {
                        self.echo(msg, cx);
                    }
                }
            }
            ServerMsg::TermLinkResolved {
                buf_id: _,
                req_id,
                row,
                start_col,
                end_col,
                target,
            } => {
                if let Some((term_id, _qrow, _qcol, purpose)) =
                    self.multiplexer_clients.pending_term_links.remove(&req_id)
                {
                    match (purpose, target) {
                        (RemoteTermLinkPurpose::Open, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            self.open_remote_term_link_target(alias, term_target, cx);
                        }
                        (RemoteTermLinkPurpose::ContextMenu { seq }, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            self.context_menu_set_terminal_link(
                                seq,
                                alias.to_string(),
                                term_target,
                                cx,
                            );
                        }
                        (RemoteTermLinkPurpose::Hover, Some(wire_target)) => {
                            let term_target = term_target_from_wire_link(wire_target);
                            let label = match &term_target {
                                crate::terminal::TermLinkTarget::Url(u) => {
                                    format!("Open URL: {u}")
                                }
                                crate::terminal::TermLinkTarget::File { path, line, col } => {
                                    match (line, col) {
                                        (Some(l), Some(c)) => {
                                            format!("Open {alias}:{}:{l}:{c}", path.display())
                                        }
                                        (Some(l), None) => {
                                            format!("Open {alias}:{}:{l}", path.display())
                                        }
                                        _ => format!("Open {alias}:{}", path.display()),
                                    }
                                }
                            };
                            self.terminal_hover = Some(terminal::TerminalHoverLink {
                                term_id,
                                row,
                                start_col,
                                end_col,
                                target: term_target,
                            });
                            self.echo(label, cx);
                            cx.notify();
                        }
                        (RemoteTermLinkPurpose::Hover, None) => {
                            if self
                                .terminal_hover
                                .as_ref()
                                .is_some_and(|h| h.term_id == term_id)
                            {
                                self.terminal_hover = None;
                                cx.notify();
                            }
                        }
                        (
                            RemoteTermLinkPurpose::Open | RemoteTermLinkPurpose::ContextMenu { .. },
                            None,
                        ) => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_remote_grid_hex_msg(&mut self, alias: &str, msg: ServerMsg, cx: &mut Context<Self>) {
        match msg {
            ServerMsg::GridSnapshot {
                buf_id,
                rev,
                meta,
                window,
            } => {
                self.apply_remote_grid_snapshot(alias, buf_id, rev, meta, window);
                cx.notify();
            }
            ServerMsg::GridDelta {
                buf_id,
                rev,
                origin_client: _,
                ack_client_op: _,
                delta,
            } => {
                self.apply_remote_grid_delta(alias, buf_id, rev, delta);
                cx.notify();
            }
            ServerMsg::HexSnapshot {
                buf_id,
                rev,
                byte_len,
                page_offset,
                bytes_b64,
            } => {
                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                let alloc_len = byte_len.min(crate::multiplexer::MAX_EDIT_BYTES);
                let mut full = vec![0u8; alloc_len];
                let end = page_offset.saturating_add(bytes.len()).min(alloc_len);
                if page_offset < end {
                    full[page_offset..end].copy_from_slice(&bytes[..end - page_offset]);
                }
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                        r.disconnected = false;
                    }
                    doc.hex = Some(Box::new(hexbuf::HexDoc::new(full)));
                }
                cx.notify();
            }
            ServerMsg::HexDelta {
                buf_id,
                rev,
                origin_client: _,
                ack_client_op: _,
                op,
                new_len: _,
            } => {
                if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
                    if let Some(r) = doc.remote.as_deref_mut() {
                        r.rev = rev;
                    }
                    if let Some(hex) = doc.hex.as_deref_mut() {
                        match op {
                            HexMutation::Overwrite { offset, bytes_b64 } => {
                                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                                let start = offset.min(hex.data.len());
                                let remove = bytes.len().min(hex.data.len().saturating_sub(start));
                                hex.data.splice(start, remove, &bytes, start);
                            }
                            HexMutation::Insert { offset, bytes_b64 } => {
                                let bytes = B64.decode(&bytes_b64).unwrap_or_default();
                                let start = offset.min(hex.data.len());
                                hex.data.splice(start, 0, &bytes, start);
                            }
                            HexMutation::Delete { offset, len } => {
                                let start = offset.min(hex.data.len());
                                let remove = len.min(hex.data.len().saturating_sub(start));
                                hex.data.splice(start, remove, &[], start);
                            }
                        }
                        doc.modified = true;
                    }
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn handle_remote_ui_msg(&mut self, alias: &str, msg: ServerMsg, cx: &mut Context<Self>) {
        match msg {
            ServerMsg::PresenceUpdate { buf_id, peers } => {
                let my_client_id = self
                    .multiplexer_clients
                    .connections
                    .get(alias)
                    .map(|c| c.client_id);
                if let Some(doc) = self.remote_doc_mut(alias, buf_id)
                    && let Some(r) = doc.remote.as_deref_mut()
                {
                    r.remote_peers = peers
                        .into_iter()
                        .filter(|p| Some(p.client_id) != my_client_id)
                        .collect();
                }
                cx.notify();
            }
            ServerMsg::PromptRequest {
                prompt_id,
                buf_id: _,
                kind,
                prompt,
                initial,
                candidates,
            } => {
                // Open the minibuffer/Helm FIRST so its stale-prompt cleanup cancels
                // any prior prompt rather than the new one we are about to record.
                match kind {
                    PromptKind::Confirm => {
                        self.open_minibuffer(
                            &prompt,
                            MinibufferPurpose::SchemeYesNo("multiplexer--prompt-answer".into()),
                            initial.as_deref().unwrap_or(""),
                            cx,
                        );
                    }
                    PromptKind::Choice if !candidates.is_empty() => {
                        let source_name = prompt.trim_end_matches(": ").trim().to_string();
                        let source = HelmSource {
                            name: if source_name.is_empty() {
                                "Choose".into()
                            } else {
                                source_name
                            },
                            candidates,
                            annotations: HashMap::new(),
                            dynamic: None,
                            raw: false,
                            action: HelmAction::Scheme(vec![(
                                "Select".into(),
                                "multiplexer--prompt-answer".into(),
                            )]),
                            preview: None,
                            tab_group_id: None,
                        };
                        self.helm_open(prompt, vec![source], initial.unwrap_or_default(), cx);
                    }
                    PromptKind::Minibuffer | PromptKind::Choice => {
                        self.open_minibuffer(
                            &prompt,
                            MinibufferPurpose::SchemeCallback("multiplexer--prompt-answer".into()),
                            initial.as_deref().unwrap_or(""),
                            cx,
                        );
                    }
                }
                self.multiplexer_clients.active_remote_prompt =
                    Some((alias.to_string(), prompt_id));
                cx.notify();
            }
            ServerMsg::Echo { message } => {
                self.echo(message, cx);
                cx.notify();
            }
            ServerMsg::TransientOpen {
                transient_id,
                buf_id,
                title,
                sticky,
                columns,
            } => {
                if self
                    .multiplexer_clients
                    .active_remote_transient
                    .as_ref()
                    .is_some_and(|(a, _, _)| a != alias)
                {
                    self.multiplexer_client_dismiss_transient();
                }
                let script_columns: Vec<crate::script::TransientColumn> = columns
                    .into_iter()
                    .map(|col| crate::script::TransientColumn {
                        title: col.title,
                        rows: col
                            .rows
                            .into_iter()
                            .map(|r| crate::script::TransientItem {
                                key: r.key,
                                label: r.label,
                                command: r.command,
                            })
                            .collect(),
                    })
                    .collect();
                self.multiplexer_clients.active_remote_transient =
                    Some((alias.to_string(), transient_id, buf_id));
                self.open_transient(title, script_columns, sticky, cx);
            }
            ServerMsg::TransientClose { transient_id } => {
                if self
                    .multiplexer_clients
                    .active_remote_transient
                    .as_ref()
                    .is_some_and(|(a, id, _)| a == alias && *id == transient_id)
                {
                    self.multiplexer_clients.active_remote_transient = None;
                    self.transient_quit(cx);
                }
            }
            ServerMsg::HostShuttingDown { reason } => {
                self.echo(
                    format!("multiplexer({alias}): host shutting down ({reason})"),
                    cx,
                );
                if self
                    .multiplexer_clients
                    .active_remote_prompt
                    .as_ref()
                    .is_some_and(|(a, _)| a == alias)
                {
                    self.multiplexer_clients.active_remote_prompt = None;
                }
                if self
                    .multiplexer_clients
                    .active_remote_transient
                    .as_ref()
                    .is_some_and(|(a, _, _)| a == alias)
                {
                    self.multiplexer_clients.active_remote_transient = None;
                    self.transient = None;
                }
                self.mark_host_docs_disconnected(alias, true);
                self.publish_multiplexer_ui_snapshot();
                self.refresh_multiplexer_dashboard(cx);
                cx.notify();
            }
            ServerMsg::Error {
                code,
                message,
                client_op_id,
            } => {
                self.multiplexer_clients.pending_open_magit.remove(alias);
                if let Some(op_id) = client_op_id {
                    // Roll back rejected optimistic edit by clearing inflight/pending
                    // and requesting a clean snapshot from the host!
                    let mut to_resync = Vec::new();
                    for doc in self.docs_mut() {
                        if let Some(r) = doc.remote.as_deref_mut()
                            && r.host_alias == alias
                            && r.inflight.as_ref().is_some_and(|(id, _)| *id == op_id)
                        {
                            r.inflight = None;
                            r.pending.clear();
                            to_resync.push(r.remote_buf_id);
                        }
                    }
                    if let Some(conn) = self.multiplexer_clients.connections.get(alias) {
                        for buf_id in to_resync {
                            conn.handle.send(ClientMsg::Subscribe {
                                buf_id,
                                last_seen_rev: None,
                                viewport: None,
                            });
                        }
                    }
                } else if code == ErrorCode::ResyncRequired {
                    self.resubscribe_open_docs_for(alias, true);
                }
                self.echo(format!("multiplexer({alias}): {message}"), cx);
                cx.notify();
            }
            ServerMsg::Pong { .. }
            | ServerMsg::PathCompletions { .. }
            | ServerMsg::SearchResults { .. }
            | ServerMsg::LspResponse { .. } => {}
            _ => {}
        }
    }

    fn apply_remote_decorations(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        dec: DecorationState,
        cx: &mut Context<Self>,
    ) {
        let blob_dir = multiplexer_cache_dir().join("blobs");
        let _ = std::fs::create_dir_all(&blob_dir);

        let host_has_prose_images = self
            .multiplexer_clients
            .connections
            .get(alias)
            .and_then(|c| c.session.as_ref())
            .is_none_or(|s| {
                s.capabilities.is_empty() || s.capabilities.iter().any(|c| c == "prose_images")
            });
        let mut to_fetch: Vec<String> = Vec::new();
        let mut to_decode: Vec<PathBuf> = Vec::new();
        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            doc.line_faces = dec
                .line_faces
                .into_iter()
                .map(|(l, f)| (l, SharedString::from(f)))
                .collect();
            doc.line_icons = dec
                .line_icons
                .into_iter()
                .map(|(l, icons)| {
                    (
                        l,
                        icons
                            .into_iter()
                            .map(|(col, asset, tint)| {
                                (col, SharedString::from(asset), tint.map(SharedString::from))
                            })
                            .collect(),
                    )
                })
                .collect();
            doc.gutter_dots = dec
                .gutter_dots
                .into_iter()
                .map(|(l, f)| (l, SharedString::from(f)))
                .collect();
            doc.diff_marks = dec
                .diff_marks
                .into_iter()
                .filter_map(|(l, s)| {
                    let m = match s.as_str() {
                        "added" => DiffMark::Added,
                        "modified" => DiffMark::Modified,
                        "removed" => DiffMark::Removed,
                        _ => return None,
                    };
                    Some((l, m))
                })
                .collect();
            doc.overlays.faces = dec
                .overlay_faces
                .into_iter()
                .map(|(s, e, f)| (s..e, SharedString::from(f)))
                .collect();
            doc.overlays.hidden = dec.hidden_ranges.into_iter().map(|(s, e)| s..e).collect();
            doc.overlays.folds = dec.folds.into_iter().map(|(s, e)| s..e).collect();
            doc.overlays.suffixes = dec
                .suffixes
                .into_iter()
                .map(|(l, (t, f))| (l, (SharedString::from(t), SharedString::from(f))))
                .collect();
            doc.overlays.indents = dec.indents;
            doc.overlays.scales = dec.scales;
            doc.overlays.fold_markers = dec.fold_markers;
            doc.overlays.wrap_rev = doc.overlays.wrap_rev.wrapping_add(1);
            doc.line_images.clear();
            for img in dec.line_images {
                let Some(sha) = normalize_blob_sha256(&img.sha256) else {
                    continue;
                };
                let cached = blob_dir.join(format!("{sha}.png"));
                if cached.exists() {
                    to_decode.push(cached.clone());
                } else {
                    to_fetch.push(sha);
                }
                doc.line_images.insert(img.line, (cached, img.width));
            }
            if host_has_prose_images {
                doc.prose_remote_blobs.clear();
            }
            for (src, raw_sha) in dec.prose_images {
                let Some(sha) = normalize_blob_sha256(&raw_sha) else {
                    continue;
                };
                let cached = blob_dir.join(format!("{sha}.png"));
                if cached.exists() {
                    to_decode.push(cached.clone());
                } else {
                    to_fetch.push(sha);
                }
                doc.prose_remote_blobs.insert(src, cached);
            }
        }
        self.enqueue_remote_blob_fetches(alias, &blob_dir, to_decode, to_fetch, cx);
    }

    fn enqueue_remote_blob_fetches(
        &mut self,
        alias: &str,
        blob_dir: &Path,
        to_decode: Vec<PathBuf>,
        to_fetch: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        for path in to_decode {
            self.ensure_remote_image_decoded(path, cx);
        }
        if !to_fetch.is_empty()
            && let Some(conn) = self.multiplexer_clients.connections.get(alias)
        {
            let handle = conn.handle.clone();
            let tx = self.multiplexer_clients.ensure_drain(cx);
            for sha in to_fetch {
                if !self.multiplexer_clients.pending_blobs.insert(sha.clone()) {
                    continue;
                }
                let h = handle.clone();
                let tx_c = tx.clone();
                let target = blob_dir.join(format!("{sha}.png"));
                std::thread::spawn(move || {
                    match h
                        .fetch_blob(&sha)
                        .and_then(|bytes| write_bytes_atomic_private(&target, &bytes))
                    {
                        Ok(()) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobReady {
                                sha256: sha,
                                path: target,
                            });
                        }
                        Err(_) => {
                            let _ = tx_c.unbounded_send(MultiplexerClientUiEvent::BlobFailed {
                                sha256: sha,
                            });
                        }
                    }
                });
            }
        }
    }

    fn ensure_remote_image_decoded(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.image_cache.contains_key(&path) {
            return;
        }
        let decode_path = path.clone();
        let decode = cx
            .background_executor()
            .spawn(async move { load_inline_image(&decode_path) });
        cx.spawn(async move |this, cx| {
            let decoded = decode.await;
            this.update(cx, |editor, cx| {
                if let Some(img) = decoded {
                    editor.image_cache.insert(path, img);
                    editor.ensure_cursor_visible();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Fetch and decode any Kitty Graphics images referenced by a remote
    /// terminal snapshot via `GET /v1/blobs/{sha256}`.
    fn fetch_remote_term_images(
        &mut self,
        alias: &str,
        images: &[WireTermImagePlacement],
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        let blob_dir = multiplexer_cache_dir().join("blobs");
        let mut to_fetch = Vec::new();
        let mut to_decode = Vec::new();
        for img in images {
            let Some(sha) = normalize_blob_sha256(&img.sha256) else {
                continue;
            };
            let cached = blob_dir.join(format!("{sha}.png"));
            if cached.exists() {
                to_decode.push(cached);
            } else {
                to_fetch.push(sha);
            }
        }
        self.enqueue_remote_blob_fetches(alias, &blob_dir, to_decode, to_fetch, cx);
    }

    fn apply_remote_grid_snapshot(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        rev: u64,
        meta: GridMeta,
        viewport: GridViewportData,
    ) {
        let sheet_name = meta
            .sheets
            .get(viewport.sheet)
            .map(|s| s.name.as_str())
            .unwrap_or("Sheet1");
        let cells: Vec<(usize, usize, String)> = viewport
            .cells
            .iter()
            .map(|c| {
                let (stored, _) = wire_cell_to_stored(c);
                (c.row, c.col, stored)
            })
            .collect();
        let wb = sheets::grid::model::Workbook::from_cells(sheet_name, cells);
        let mut gd = grid::GridDoc::new(wb, Some("csv".into()), 0, &self.grid_ui.opts);
        if let Some(s) = meta.sheets.get(viewport.sheet) {
            gd.view.frozen_rows = s.frozen_rows;
            gd.view.frozen_cols = s.frozen_cols;
        }
        for c in &viewport.cells {
            if let Some(st) = &c.style {
                let mut fmt = gd.formats.get(c.row, c.col);
                apply_wire_cell_style(&mut fmt, st);
                gd.formats.set(c.row, c.col, fmt);
            }
        }
        let opts_has_formulas = viewport
            .cells
            .iter()
            .any(|c| c.raw.as_deref().is_some_and(|r| r.starts_with('=')));
        if opts_has_formulas {
            gd.had_formulas = true;
            let src = sheets::WorkbookSource::with_other_sheets(&gd.wb, 0, &gd.xlsx.other_sheets);
            gd.formulas.rebuild(&src);
            gd.formulas.recalc(&src, None);
        }

        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            if let Some(r) = doc.remote.as_deref_mut() {
                r.rev = rev;
                r.disconnected = false;
            }
            doc.modified = meta.modified;
            doc.read_only = meta.read_only;
            doc.grid = Some(Box::new(gd));
        }
    }

    fn apply_remote_grid_delta(
        &mut self,
        alias: &str,
        buf_id: BufferId,
        rev: u64,
        delta: GridAppliedDelta,
    ) {
        let invalidate = delta.invalidate_viewport;
        let delta_sheet = delta.sheet;
        if let Some(doc) = self.remote_doc_mut(alias, buf_id) {
            if let Some(r) = doc.remote.as_deref_mut() {
                r.rev = rev;
            }
            if let Some(gd) = doc.grid.as_deref_mut() {
                let sheet = delta.sheet.min(gd.wb.sheets().len().saturating_sub(1));
                let mut changed = Vec::new();
                for c in &delta.cells {
                    let (stored, is_formula) = wire_cell_to_stored(c);
                    if is_formula {
                        gd.had_formulas = true;
                    }
                    gd.wb.set_cell(sheet, c.row, c.col, &stored);
                    if let Some(st) = &c.style {
                        let mut fmt = gd.formats.get(c.row, c.col);
                        apply_wire_cell_style(&mut fmt, st);
                        gd.formats.set(c.row, c.col, fmt);
                    }
                    changed.push((c.row, c.col));
                }
                if gd.had_formulas || gd.formulas.formula_count() > 0 {
                    let src = sheets::WorkbookSource::with_other_sheets(
                        &gd.wb,
                        sheet,
                        &gd.xlsx.other_sheets,
                    );
                    if invalidate {
                        gd.formulas.rebuild(&src);
                    } else {
                        gd.formulas.cells_changed(&src, &changed);
                    }
                    gd.formulas.recalc(&src, None);
                }
                doc.modified = true;
            }
        }
        if invalidate && let Some(conn) = self.multiplexer_clients.connections.get(alias) {
            conn.handle.send(ClientMsg::UpdateViewport {
                buf_id,
                viewport: ViewportHint::Grid {
                    sheet: delta_sheet,
                    row_start: 0,
                    row_end: 200,
                    col_start: 0,
                    col_end: 40,
                },
            });
        }
    }

    // ── Lookup & reconnect helpers ──────────────────────────────────────────

    fn remote_doc_mut(&mut self, alias: &str, remote_buf_id: BufferId) -> Option<&mut Document> {
        self.docs_mut().find(|d| {
            d.remote
                .as_deref()
                .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
        })
    }

    fn is_remote_doc_active(&self, alias: &str, remote_buf_id: BufferId) -> bool {
        self.active
            .remote
            .as_deref()
            .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
    }

    pub(super) fn mark_host_docs_disconnected(&mut self, alias: &str, disconnected: bool) {
        for doc in self.docs_mut() {
            if let Some(r) = doc.remote.as_deref_mut()
                && r.host_alias == alias
            {
                r.disconnected = disconnected;
                if disconnected {
                    r.remote_peers.clear();
                }
            }
        }
    }

    fn resubscribe_open_docs_for(&mut self, alias: &str, force_snapshot: bool) {
        let mut to_sub = Vec::new();
        for doc in self.docs_mut() {
            if let Some(r) = doc.remote.as_deref_mut()
                && r.host_alias == alias
            {
                let need_full = force_snapshot || r.inflight.is_some() || !r.pending.is_empty();
                if need_full {
                    r.inflight = None;
                    r.pending.clear();
                }
                to_sub.push((r.remote_buf_id, (!need_full).then_some(r.rev)));
            }
        }
        let Some(conn) = self.multiplexer_clients.connections.get(alias) else {
            return;
        };
        for (buf_id, last_seen_rev) in to_sub {
            conn.handle.send(ClientMsg::Subscribe {
                buf_id,
                last_seen_rev,
                viewport: None,
            });
        }
    }
}
