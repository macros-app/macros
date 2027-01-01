//! Foreground host request dispatcher, buffer/tab-group snapshots, and client message router.

use super::*;

impl Editor {
    pub(super) fn handle_multiplexer_host_request(
        &mut self,
        req: MultiplexerHostRequest,
        cx: &mut Context<Self>,
    ) {
        match req {
            MultiplexerHostRequest::ListBuffers(reply) => {
                let list = self.multiplexer_list_buffers();
                let _ = reply.send(list);
            }
            MultiplexerHostRequest::ListTabGroups(reply) => {
                let groups = self.multiplexer_list_tab_groups();
                let _ = reply.send(groups);
            }
            MultiplexerHostRequest::ListBuffersAndTabGroups(reply) => {
                let list = self.multiplexer_list_buffers();
                let groups = self.multiplexer_list_tab_groups();
                let _ = reply.send((list, groups));
            }
            MultiplexerHostRequest::GetThemePalette(reply) => {
                let palette = cx.global::<crate::theme::Theme>().to_wire_palette();
                let _ = reply.send(palette);
            }
            MultiplexerHostRequest::Subscribe {
                client_id,
                buf_id,
                last_seen_rev,
                viewport,
                reply,
            } => {
                let res = self.multiplexer_subscribe(client_id, buf_id, last_seen_rev, viewport);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::ReadBufferBytes {
                buf_id,
                offset,
                len,
                reply,
            } => {
                let res = self.multiplexer_read_buffer_bytes(buf_id, offset, len);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::UploadBufferImage {
                buf_id,
                filename,
                bytes,
                reply,
            } => {
                let res = self.multiplexer_upload_buffer_image(buf_id, &filename, &bytes, cx);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::ClientMsg {
                client_id,
                perms,
                msg,
                reply,
            } => {
                let res = self.multiplexer_handle_client_msg(client_id, &perms, msg, cx);
                let _ = reply.send(res);
            }
            MultiplexerHostRequest::TermInput {
                client_id,
                buf_id,
                bytes,
            } => {
                if let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    if let Some(tid) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                        .map(|t| t.id)
                    {
                        self.terminal_input_remote(tid, bytes, cx);
                    }
                }
            }
            MultiplexerHostRequest::ClientUnsubscribed { client_id, buf_id } => {
                let resize = self.multiplexer_host.as_ref().and_then(|host| {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    sync.buffers
                        .get_mut(&buf_id)
                        .and_then(|state| state.term_resize.on_remote_leave(policy, client_id))
                });
                if let Some((c, r)) = resize {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
            }
            MultiplexerHostRequest::ClientSuspended(client_id) => {
                let mut resizes: Vec<(BufferId, u16, u16)> = Vec::new();
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    for (&buf_id, state) in sync.buffers.iter_mut() {
                        if let Some((c, r)) = state.term_resize.on_remote_leave(policy, client_id) {
                            resizes.push((buf_id, c, r));
                        }
                    }
                }
                for (buf_id, c, r) in resizes {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
            }
            MultiplexerHostRequest::ClientDisconnected(client_id) => {
                let mut resizes: Vec<(BufferId, u16, u16)> = Vec::new();
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    let policy = sync.resize_policy;
                    for (&buf_id, state) in sync.buffers.iter_mut() {
                        if let Some((c, r)) = state.term_resize.on_remote_leave(policy, client_id) {
                            resizes.push((buf_id, c, r));
                        }
                    }
                    sync.pending_prompts
                        .retain(|_, p| p.client_id() != client_id);
                    sync.pending_transients
                        .retain(|_, t| t.client_id != client_id);
                }
                for (buf_id, c, r) in resizes {
                    self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
                }
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::OwnerResolved {
                user_id,
                login,
                is_tagged,
            } => {
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    sync.owner_user_id = user_id;
                    sync.owner_login = login;
                    sync.host_is_tagged = is_tagged;
                }
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::StatusChanged => {
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostRequest::Log(line) => {
                self.append_to_log_buffer("*multiplexer-log*", &line);
            }
        }
    }

    pub(in crate::editor) fn multiplexer_list_buffers(&self) -> Vec<BufferSummary> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let sync = host.sync.lock().unwrap();
        let mut out = Vec::new();
        for doc in std::iter::once(&self.active).chain(self.inactive.iter()) {
            if sync.is_buffer_allowed(doc) {
                out.push(self.multiplexer_summary_of(doc, sync.current_rev(doc.id)));
            }
        }
        out
    }

    fn build_wire_pane_layout(
        &self,
        layout: &WindowLayout,
        panes: &[Pane],
        sync: &HostSyncStore,
        is_active_ws: bool,
    ) -> Option<WirePaneLayout> {
        match layout {
            WindowLayout::Leaf(pane_id) => {
                let buf_name = if is_active_ws && *pane_id == self.selected_pane {
                    self.active.name.as_str()
                } else {
                    panes.iter().find(|p| p.id == *pane_id)?.buffer.as_str()
                };
                let doc = self.doc_by_name(buf_name)?;
                if !sync.is_buffer_allowed(doc) {
                    return None;
                }
                Some(WirePaneLayout::Leaf {
                    pane_id: *pane_id,
                    buf_id: doc.id,
                })
            }
            WindowLayout::Split {
                axis, ratio, a, b, ..
            } => {
                let wa = self.build_wire_pane_layout(a, panes, sync, is_active_ws);
                let wb = self.build_wire_pane_layout(b, panes, sync, is_active_ws);
                match (wa, wb) {
                    (Some(a), Some(b)) => Some(WirePaneLayout::Split {
                        vertical: axis.is_vertical(),
                        ratio: *ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }

    /// Snapshot all local host workspace tab groups and their split-pane layouts,
    /// pruning any excluded/private buffers.
    pub(in crate::editor) fn multiplexer_list_tab_groups(&self) -> Vec<WireTabGroup> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let sync = host.sync.lock().unwrap();
        let mut out = Vec::new();
        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            // Never re-export remote tab groups hosted on another machine.
            if ws.host.is_remote() {
                continue;
            }
            let is_active_ws = ws_idx == self.active_workspace_idx;
            let (layout_ref, panes_ref, raw_selected, raw_zoomed) = if is_active_ws {
                (
                    &self.layout,
                    self.panes.as_slice(),
                    self.selected_pane,
                    self.zoomed_pane(),
                )
            } else {
                (
                    &ws.layout,
                    ws.panes.as_slice(),
                    ws.selected_pane,
                    ws.zoomed_pane,
                )
            };
            let Some(wire_layout) =
                self.build_wire_pane_layout(layout_ref, panes_ref, &sync, is_active_ws)
            else {
                continue;
            };
            let leaves = wire_layout.leaves();
            let Some(&(first_pane_id, _)) = leaves.first() else {
                continue;
            };
            let selected_pane = if wire_layout.contains_pane(raw_selected) {
                raw_selected
            } else {
                first_pane_id
            };
            let zoomed_pane = raw_zoomed
                .filter(|&z| wire_layout.leaf_count() > 1 && wire_layout.contains_pane(z));

            // Compute workspace directory (matching local `titlebar_tabs` priority).
            let mut prioritized: Vec<(usize, &Document, titlebar_menu::BufferTabTier)> = leaves
                .iter()
                .filter_map(|&(pid, bid)| {
                    let doc = self.doc_by_id(bid)?;
                    Some((pid, doc, titlebar_menu::doc_tab_tier(doc)))
                })
                .collect();
            let has_non_placeholder = prioritized
                .iter()
                .any(|(_, _, tier)| *tier != titlebar_menu::BufferTabTier::Placeholder);
            if has_non_placeholder {
                prioritized
                    .retain(|(_, _, tier)| *tier != titlebar_menu::BufferTabTier::Placeholder);
            }
            prioritized.sort_by_key(|(pid, _, tier)| (*tier, *pid));
            let directory = prioritized
                .iter()
                .find_map(|(_, doc, _)| self.doc_directory(doc))
                .map(|p| p.to_string_lossy().into_owned());

            out.push(WireTabGroup {
                id: ws.id,
                active: is_active_ws,
                selected_pane,
                zoomed_pane,
                layout: wire_layout,
                directory,
                show_non_primary: ws.show_non_primary,
            });
        }
        out
    }

    fn multiplexer_subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let host = self
            .multiplexer_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "multiplexer host not active".into()))?;
        let doc = self.doc_by_id(buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        let want_highlights = host.hub.client_allows_syntax_highlights(client_id);
        let mut sync = host.sync.lock().unwrap();
        if !sync.is_buffer_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }

        let kind = self.buffer_kind_of(doc);
        match kind {
            BufferKind::Text | BufferKind::Special => {
                let state = sync.buf_state(buf_id);
                if let Some(since) = last_seen_rev
                    && let Some(deltas) = state.rev_log.deltas_since(since)
                    && deltas.iter().all(|d| !d.edits.is_empty())
                {
                    let latest_rev = deltas
                        .last()
                        .map(|d| d.rev)
                        .unwrap_or_else(|| state.rev_log.current_rev());
                    let had_deltas = !deltas.is_empty();
                    let mut out: Vec<ServerMsg> = deltas
                        .into_iter()
                        .map(|d| ServerMsg::TextDelta {
                            buf_id,
                            rev: d.rev,
                            origin_client: d.origin_client,
                            ack_client_op: None,
                            edits: d.edits.clone(),
                        })
                        .collect();
                    if want_highlights && had_deltas {
                        let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                        out.push(build_syntax_highlights_for_doc(
                            doc, buf_id, latest_rev, 0, end,
                        ));
                    }
                    return Ok(out);
                }
                let rev = state.rev_log.current_rev();
                let meta = build_text_meta(doc);
                let dec = self.build_decorations(doc, &mut sync);
                let mut out = vec![ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text: doc.buffer.full_text(),
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                }];
                if want_highlights {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    out.push(build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end));
                }
                Ok(out)
            }
            BufferKind::Terminal => {
                let term = self
                    .terminals
                    .values()
                    .find(|t| t.buffer_name == doc.name)
                    .ok_or((ErrorCode::BufferNotFound, "terminal disappeared".into()))?;
                let mut new_blobs = HashMap::new();
                let snap = snapshot_terminal(term, &mut new_blobs);
                let state = sync.buf_state(buf_id);
                state.term_delta.seed(&snap);
                let rev = state.rev_log.current_rev();
                if !new_blobs.is_empty() {
                    if sync.blobs.len() + new_blobs.len() > 128 {
                        sync.blobs.clear();
                    }
                    sync.blobs.extend(new_blobs);
                }
                Ok(vec![ServerMsg::TermSnapshot {
                    buf_id,
                    rev,
                    snapshot: snap,
                }])
            }
            BufferKind::Grid => {
                let grid = doc
                    .grid
                    .as_ref()
                    .ok_or((ErrorCode::BufferNotFound, "grid disappeared".into()))?;
                let rev = sync.current_rev(buf_id);
                let (sheet, r0, r1, c0, c1) = match viewport {
                    Some(ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    }) => (sheet, row_start, row_end, col_start, col_end),
                    _ => (0, 0, DEFAULT_GRID_ROWS, 0, DEFAULT_GRID_COLS),
                };
                if sheet >= grid.wb.sheets().len() {
                    return Err((
                        ErrorCode::InvalidRequest,
                        format!("sheet index {sheet} out of range"),
                    ));
                }
                Ok(vec![ServerMsg::GridSnapshot {
                    buf_id,
                    rev,
                    meta: build_grid_meta(grid, doc.modified, doc.read_only),
                    window: build_grid_viewport(grid, sheet, r0, r1, c0, c1),
                }])
            }
            BufferKind::Hex => {
                let hex = doc
                    .hex
                    .as_ref()
                    .ok_or((ErrorCode::BufferNotFound, "hex disappeared".into()))?;
                let rev = sync.current_rev(buf_id);
                let (off, len) = match viewport {
                    Some(ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    }) => (
                        byte_offset,
                        byte_len.min(crate::multiplexer::MAX_EDIT_BYTES),
                    ),
                    _ => (0, DEFAULT_HEX_PAGE),
                };
                let total = hex.data.len();
                let s = off.min(total);
                let e = s.saturating_add(len).min(total);
                let bytes_b64 = B64.encode(hex.data.slice(s..e));
                Ok(vec![ServerMsg::HexSnapshot {
                    buf_id,
                    rev,
                    byte_len: total,
                    page_offset: s,
                    bytes_b64,
                }])
            }
        }
    }

    fn multiplexer_read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let host = self
            .multiplexer_host
            .as_ref()
            .ok_or((ErrorCode::Internal, "multiplexer host not active".into()))?;
        let doc = self.doc_by_id(buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !host.sync.lock().unwrap().is_buffer_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(hex) = &doc.hex {
            let total = hex.data.len();
            let s = offset.min(total);
            let e = s.saturating_add(len).min(total);
            return Ok((hex.data.slice(s..e).to_vec(), total));
        }
        let text = doc.buffer.full_text();
        let b = text.as_bytes();
        let s = offset.min(b.len());
        let e = s.saturating_add(len).min(b.len());
        Ok((b[s..e].to_vec(), b.len()))
    }

    pub(super) fn multiplexer_handle_client_msg(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TextEdit {
                buf_id,
                base_rev,
                client_op_id,
                edits,
            } => self.multiplexer_apply_text_edit(
                client_id,
                buf_id,
                base_rev,
                client_op_id,
                &edits,
                cx,
            ),

            ClientMsg::TextUndo { buf_id, redo } => {
                self.multiplexer_apply_selective_undo_or_redo(client_id, buf_id, redo, cx)
            }

            ClientMsg::UpdateViewport { buf_id, viewport } => {
                match self.multiplexer_subscribe(client_id, buf_id, None, Some(viewport)) {
                    Ok(v) => v,
                    Err((code, message)) => vec![ServerMsg::Error {
                        code,
                        message,
                        client_op_id: None,
                    }],
                }
            }

            ClientMsg::GridOp {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => self.multiplexer_apply_grid_op(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => self.multiplexer_apply_hex_edit(client_id, buf_id, client_op_id, op, cx),

            ClientMsg::TermResize { buf_id, cols, rows } => {
                self.multiplexer_apply_term_resize(client_id, buf_id, cols, rows, cx);
                Vec::new()
            }

            ClientMsg::TermPaste { buf_id, text } => {
                if !text.is_empty()
                    && let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    if let Some(tid) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                        .map(|t| t.id)
                    {
                        self.terminal_paste_text_remote(tid, &text, cx);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermMouse {
                buf_id,
                button,
                kind,
                col,
                row,
                modifiers,
            } => {
                if let Some((btn, ev, mods)) = wire_mouse_to_rustty(button, kind, modifiers)
                    && let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    if ev == rustty::MouseEventKind::Press {
                        self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    }
                    if let Some(t) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                    {
                        t.send_mouse(btn, ev, col, row, mods);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermFocus { buf_id, focused } => {
                if let Some(doc) = self.doc_by_id(buf_id)
                    && self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    let name = doc.name.clone();
                    if focused {
                        self.multiplexer_host_on_remote_term_interaction(client_id, buf_id, cx);
                    }
                    if let Some(t) = self
                        .terminals
                        .values()
                        .find(|t| t.buffer_name == name && !t.exited)
                    {
                        t.send_focus(focused);
                    }
                }
                Vec::new()
            }

            ClientMsg::TermScroll {
                buf_id,
                req_id,
                display_offset,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                if perms.can_edit {
                    t.session().set_display_offset(display_offset);
                    cx.notify();
                }
                let snap = t.session().snapshot_at_offset(display_offset);
                let (lines, prompt_marks) = snapshot_rows_and_marks(&snap);
                vec![ServerMsg::TermScrollbackPage {
                    buf_id,
                    req_id,
                    display_offset: snap.display_offset,
                    scrollback_count: snap.scrollback_count,
                    lines,
                    prompt_marks,
                }]
            }

            ClientMsg::TermSearch {
                buf_id,
                req_id,
                query,
                case_sensitive,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                let scrollback_count = t
                    .session()
                    .with_terminal(|term, _| term.active_screen().scrollback.len());
                let matches = if query.is_empty() {
                    Vec::new()
                } else {
                    t.search_matches(&query, case_sensitive)
                        .into_iter()
                        .take(5000)
                        .map(|m| WireTermSearchMatch {
                            line: m.line,
                            start_col: m.start_col,
                            length: m.length,
                        })
                        .collect()
                };
                vec![ServerMsg::TermSearchResults {
                    buf_id,
                    req_id,
                    scrollback_count,
                    matches,
                }]
            }

            ClientMsg::TermPromptNav {
                buf_id,
                req_id,
                direction,
                current_display_offset,
            } => {
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if !self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer is private".into(),
                        client_op_id: None,
                    }];
                }
                let name = doc.name.clone();
                let Some(t) = self.terminals.values().find(|t| t.buffer_name == name) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: "terminal disappeared".into(),
                        client_op_id: None,
                    }];
                };
                let (display_offset, output, message) = crate::terminal::prompt_nav_for_session(
                    t.session(),
                    direction,
                    current_display_offset,
                );
                vec![ServerMsg::TermPromptNavResult {
                    buf_id,
                    req_id,
                    display_offset,
                    output,
                    message,
                }]
            }

            ClientMsg::TermResolveLink {
                buf_id,
                req_id,
                row,
                col,
                display_offset,
            } => {
                let target_res = self
                    .doc_by_id(buf_id)
                    .filter(|doc| {
                        self.multiplexer_host
                            .as_ref()
                            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
                    })
                    .and_then(|doc| {
                        let name = doc.name.as_str();
                        self.terminals.values().find(|t| t.buffer_name == name)
                    })
                    .and_then(|t| {
                        let fallback = PathBuf::from(&self.process_cwd);
                        t.link_at_viewport_offset(row, col, display_offset, &fallback)
                    });
                match target_res {
                    Some((target, start_col, end_col)) => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col,
                        end_col,
                        target: Some(wire_link_from_term_target(target)),
                    }],
                    None => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: col,
                        end_col: col,
                        target: None,
                    }],
                }
            }

            ClientMsg::SpawnTerminal { name, directory } => {
                self.multiplexer_spawn_terminal_inactive(name, directory, cx)
            }

            ClientMsg::BufferScroll {
                buf_id,
                tab_group_id,
                pane_id,
                top_line,
                h_scroll,
            } => {
                self.multiplexer_handle_buffer_scroll(
                    buf_id,
                    tab_group_id,
                    pane_id,
                    top_line,
                    h_scroll,
                    cx,
                );
                Vec::new()
            }

            ClientMsg::SplitPane {
                tab_group_id,
                pane_id,
                buf_id,
                vertical,
                ratio,
                action,
            } => self.multiplexer_handle_split_pane(
                perms,
                tab_group_id,
                pane_id,
                buf_id,
                vertical,
                ratio,
                action,
                cx,
            ),

            ClientMsg::ClosePane {
                tab_group_id,
                pane_id,
            } => self.multiplexer_handle_close_pane(tab_group_id, pane_id, cx),

            ClientMsg::NewTabGroup {
                action,
                arg,
                directory,
            } => self.multiplexer_handle_new_tab_group(perms, action, arg, directory, cx),

            ClientMsg::CloseTabGroup { tab_group_id } => {
                self.multiplexer_handle_close_tab_group(tab_group_id, cx)
            }

            ClientMsg::SpecialAction {
                buf_id,
                action,
                point,
            } => self.multiplexer_apply_special_action(client_id, perms, buf_id, action, point, cx),

            ClientMsg::PromptResponse { prompt_id, answer } => {
                self.multiplexer_handle_prompt_response(client_id, perms, prompt_id, answer, cx)
            }

            ClientMsg::TransientInvoke {
                transient_id,
                buf_id,
                command,
                point,
            } => self.multiplexer_handle_transient_invoke(
                client_id,
                transient_id,
                buf_id,
                &command,
                point,
                cx,
            ),

            ClientMsg::TransientDismiss { transient_id } => {
                self.multiplexer_handle_transient_dismiss(client_id, transient_id);
                Vec::new()
            }

            ClientMsg::SaveBuffer { buf_id } => self.multiplexer_save_buffer_by_id(buf_id, cx),

            ClientMsg::SaveBufferAs { buf_id, path } => {
                self.multiplexer_save_buffer_as_by_id(buf_id, &path, cx)
            }

            ClientMsg::OpenFile { path } => self.multiplexer_open_file_inactive(&path, cx),

            ClientMsg::OpenMagit { directory } => {
                self.multiplexer_open_magit_inactive(client_id, directory, cx)
            }

            ClientMsg::KillBuffer { buf_id } => {
                let allowed_name = self.doc_by_id(buf_id).and_then(|d| {
                    let ok = self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(d));
                    ok.then(|| d.name.clone())
                });
                if let Some(name) = allowed_name {
                    self.with_suppressed_host_broadcast(|ed| {
                        ed.close_empty_panes_showing_buffer(&name);
                        if name == ed.active.name {
                            ed.close_active_buffer_without_confirm(cx);
                        } else {
                            ed.kill_buffer_named(&name, cx);
                        }
                    });
                    self.sync_tab_groups();
                    cx.notify();
                    Vec::new()
                } else {
                    vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer not found or private".into(),
                        client_op_id: None,
                    }]
                }
            }

            ClientMsg::RenameBuffer { buf_id, name } => {
                let allowed_name = self.doc_by_id(buf_id).and_then(|d| {
                    let ok = self
                        .multiplexer_host
                        .as_ref()
                        .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(d));
                    ok.then(|| d.name.clone())
                });
                let Some(old_name) = allowed_name else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "buffer not found or private".into(),
                        client_op_id: None,
                    }];
                };
                match self.rename_buffer_named(&old_name, &name, cx) {
                    Ok(()) => Vec::new(),
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }

            ClientMsg::ListCommands {
                req_id,
                buf_id,
                query,
            } => {
                let commands = self.multiplexer_list_commands(buf_id, query.as_deref());
                vec![ServerMsg::CommandList { req_id, commands }]
            }

            ClientMsg::RequestHighlights {
                buf_id,
                start_byte,
                end_byte,
            } => {
                let Some(host) = &self.multiplexer_host else {
                    return Vec::new();
                };
                let Some(doc) = self.doc_by_id(buf_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let rev = {
                    let sync = host.sync.lock().unwrap();
                    if !sync.is_buffer_allowed(doc) {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "buffer is private".into(),
                            client_op_id: None,
                        }];
                    }
                    sync.current_rev(buf_id)
                };
                let capped_end =
                    end_byte.min(start_byte.saturating_add(MAX_REQUEST_HIGHLIGHT_BYTES));
                vec![build_syntax_highlights_for_doc(
                    doc, buf_id, rev, start_byte, capped_end,
                )]
            }

            ClientMsg::LspRequest {
                req_id,
                buf_id,
                point,
                kind,
            } => {
                let result = self.multiplexer_handle_lsp_request(buf_id, point, kind);
                vec![ServerMsg::LspResponse { req_id, result }]
            }

            ClientMsg::EvalCommand {
                command,
                args,
                buf_id,
                tab_group_id,
            } if perms.can_eval_commands => {
                let expr = if args.is_empty() {
                    format!("({command})")
                } else {
                    let quoted: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
                    format!("({command} {})", quoted.join(" "))
                };
                let target_buf_id = buf_id.unwrap_or(self.active.id);
                self.multiplexer_eval_and_intercept_ex(
                    client_id,
                    target_buf_id,
                    None,
                    &expr,
                    None,
                    tab_group_id,
                    true,
                    cx,
                )
            }

            _ => Vec::new(),
        }
    }

    // ── Text edits on active OR inactive documents without stealing focus ───
}
