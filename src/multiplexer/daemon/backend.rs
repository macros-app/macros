//! [`MultiplexerBackend`] implementation backed by a thread-safe [`super::SessionCore`].

use super::*;

/// [`MultiplexerBackend`] backed directly by a thread-safe headless [`SessionCore`].
pub struct HeadlessMultiplexerBackend {
    pub core: Arc<Mutex<SessionCore>>,
    pub hub: Arc<MultiplexerHub>,
}

impl HeadlessMultiplexerBackend {
    fn save_daemon_buffer(&self, buf_id: BufferId, new_path: Option<&str>) -> Vec<ServerMsg> {
        let (path, data, saved_rev, relocated_snapshot) = {
            let mut core = self.core.lock().unwrap();
            let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            }
            if let Some(raw_target) = new_path {
                let trimmed = raw_target.trim();
                if trimmed.is_empty() {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "save path cannot be empty".into(),
                        client_op_id: None,
                    }];
                }
                let mut target = PathBuf::from(crate::util::expand_tilde(trimmed));
                let cur_name = core.docs[&buf_id].name.clone();
                if trimmed.ends_with('/') || target.is_dir() {
                    target.push(&cur_name);
                }
                let base = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| cur_name.clone());
                let path_str = target.to_string_lossy();
                if is_excluded_buffer(&base, Some(&path_str), &core.exclude_patterns) {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: format!("path '{}' is excluded by host policy", target.display()),
                        client_op_id: None,
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                doc.path = Some(target);
                doc.name = base;
            }
            let Some(path) = core.docs[&buf_id].path.clone() else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: "buffer has no visited file path".into(),
                    client_op_id: None,
                }];
            };

            let is_prose = matches!(
                core.docs[&buf_id].major_mode.as_str(),
                "prose-mode" | "prose" | "writer-mode" | "writer"
            );
            let mut relocated_any = false;
            if is_prose {
                let staged_root = core
                    .uploads_dir_override
                    .clone()
                    .unwrap_or_else(|| crate::multiplexer::multiplexer_cache_dir().join("uploads"));
                let text = core.docs[&buf_id].buffer.full_text();
                let (updated, relocated) = crate::prose::image::relocate_staged_images_in_markdown(
                    &text,
                    &staged_root,
                    &path,
                    crate::prose::image::DEFAULT_PROSE_IMAGE_DIR,
                );
                if !relocated.is_empty() {
                    relocated_any = true;
                    let doc = core.docs.get_mut(&buf_id).unwrap();
                    let len = doc.buffer.len();
                    doc.buffer.replace(0..len, &updated);
                    doc.rev_log.push_full_replace(HOST_CLIENT_ID);
                    for r in &relocated {
                        if let Ok(bytes) = std::fs::read(&r.dest_path) {
                            core.blobs.entry(r.sha256.clone()).or_insert(bytes);
                        }
                    }
                }
            }

            let doc = &core.docs[&buf_id];
            let data = if let Some(grid) = doc.grid.as_deref() {
                match grid.to_save_bytes() {
                    Ok(b) => b,
                    Err(e) => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: e,
                            client_op_id: None,
                        }];
                    }
                }
            } else if let Some(hex) = &doc.hex_bytes {
                hex.clone()
            } else {
                doc.buffer.full_text().into_bytes()
            };
            let saved_rev = doc.rev_log.current_rev();
            let snapshot = if relocated_any || new_path.is_some() {
                let text = doc.buffer.full_text();
                let name = doc.name.clone();
                let path_s = doc.path.as_ref().map(|p| p.to_string_lossy().into_owned());
                let major_mode = doc.major_mode.clone();
                let read_only = doc.read_only;
                let prose_images = if is_prose {
                    collect_daemon_prose_images(&text, Some(&path), &mut core.blobs)
                } else {
                    HashMap::new()
                };
                Some(ServerMsg::TextSnapshot {
                    buf_id,
                    rev: saved_rev,
                    text,
                    meta: Box::new(TextMeta {
                        name,
                        path: path_s,
                        major_mode,
                        minor_modes: vec![],
                        modified: false,
                        read_only,
                        special_mode: None,
                        narrow: None,
                        locals: HashMap::new(),
                    }),
                    decorations: Box::new(DecorationState {
                        prose_images,
                        ..Default::default()
                    }),
                })
            } else {
                None
            };
            (path, data, saved_rev, snapshot)
        };
        if let Err(e) = write_file_atomic(&path, &data) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: format!("save {}: {e}", path.display()),
                client_op_id: None,
            }];
        }
        let summary = {
            let mut core = self.core.lock().unwrap();
            let Some(doc) = core.docs.get_mut(&buf_id) else {
                return vec![];
            };
            if doc.rev_log.current_rev() == saved_rev {
                doc.modified = false;
            }
            SessionCore::summary_of(doc)
        };
        if let Some(snap) = relocated_snapshot {
            self.hub.broadcast_to_subscribers(buf_id, snap);
        }
        self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        vec![]
    }
}

impl MultiplexerBackend for HeadlessMultiplexerBackend {
    fn session_id(&self) -> String {
        self.core.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.core.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.core.lock().unwrap().cwd.clone()
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "text".into(),
            "terminal".into(),
            "term_paste".into(),
            "term_rich".into(),
            "term_scrollback".into(),
            "spawn_terminal".into(),
            "uploads".into(),
            "prose_images".into(),
            "grid".into(),
            "hex".into(),
            "deflate".into(),
        ]
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        let core = self.core.lock().unwrap();
        let mut out: Vec<BufferSummary> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(SessionCore::summary_of)
            .collect();
        out.sort_by_key(|b| b.buf_id);
        out
    }

    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let want_highlights = self.hub.client_allows_syntax_highlights(client_id);
        let mut core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(since) = last_seen_rev
            && doc.kind == BufferKind::Text
            && let Some(catchup) = doc.rev_log.deltas_since(since)
        {
            let latest_rev = catchup
                .last()
                .map(|d| d.rev)
                .unwrap_or_else(|| doc.rev_log.current_rev());
            let had_deltas = !catchup.is_empty();
            let mut out: Vec<ServerMsg> = catchup
                .into_iter()
                .map(|op| ServerMsg::TextDelta {
                    buf_id,
                    rev: op.rev,
                    origin_client: op.origin_client,
                    ack_client_op: None,
                    edits: op.edits.clone(),
                })
                .collect();
            if want_highlights && had_deltas {
                let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                out.push(build_daemon_syntax_highlights(doc, latest_rev, 0, end));
            }
            return Ok(out);
        }
        match doc.kind {
            BufferKind::Hex => {
                let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                let (offset, len) = match viewport {
                    Some(ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    }) => (byte_offset.min(bytes.len()), byte_len.min(256 * 1024)),
                    _ => (0, 64 * 1024),
                };
                let end = (offset + len).min(bytes.len());
                Ok(vec![ServerMsg::HexSnapshot {
                    buf_id,
                    rev: doc.rev_log.current_rev(),
                    byte_len: bytes.len(),
                    page_offset: offset,
                    bytes_b64: B64.encode(&bytes[offset..end]),
                }])
            }
            BufferKind::Terminal => {
                let mut new_blobs = HashMap::new();
                let (rev, snapshot) = {
                    let Some(term) = doc.terminal.as_ref() else {
                        return Err((ErrorCode::Internal, "missing terminal backend".into()));
                    };
                    (
                        doc.rev_log.current_rev(),
                        snapshot_headless_terminal(term, &mut new_blobs),
                    )
                };
                if !new_blobs.is_empty() {
                    if core.blobs.len() + new_blobs.len() > 64 {
                        core.blobs.clear();
                    }
                    core.blobs.extend(new_blobs);
                }
                Ok(vec![ServerMsg::TermSnapshot {
                    buf_id,
                    rev,
                    snapshot,
                }])
            }
            BufferKind::Grid => {
                let Some(grid) = doc.grid.as_deref() else {
                    return Err((ErrorCode::Internal, "missing grid backend".into()));
                };
                let (sheet, r0, r1, c0, c1) = match viewport {
                    Some(ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    }) => (sheet, row_start, row_end, col_start, col_end),
                    _ => (grid.active_sheet, 0, 200, 0, 40),
                };
                Ok(vec![ServerMsg::GridSnapshot {
                    buf_id,
                    rev: doc.rev_log.current_rev(),
                    meta: grid.meta(doc.modified, doc.read_only),
                    window: grid.viewport_data(sheet, r0, r1, c0, c1),
                }])
            }
            _ => {
                let text = doc.buffer.full_text();
                let doc_path = doc.path.clone();
                let is_prose = matches!(
                    doc.major_mode.as_str(),
                    "prose-mode" | "prose" | "writer-mode" | "writer"
                );
                let prose_images = if is_prose {
                    collect_daemon_prose_images(&text, doc_path.as_deref(), &mut core.blobs)
                } else {
                    HashMap::new()
                };
                let doc = core.docs.get(&buf_id).unwrap();
                let rev = doc.rev_log.current_rev();
                let mut out = vec![ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text,
                    meta: Box::new(TextMeta {
                        name: doc.name.clone(),
                        path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                        major_mode: doc.major_mode.clone(),
                        minor_modes: vec![],
                        modified: doc.modified,
                        read_only: doc.read_only,
                        special_mode: None,
                        narrow: None,
                        locals: HashMap::new(),
                    }),
                    decorations: Box::new(DecorationState {
                        prose_images,
                        ..Default::default()
                    }),
                }];
                if want_highlights {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    out.push(build_daemon_syntax_highlights(doc, rev, 0, end));
                }
                Ok(out)
            }
        }
    }

    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(bytes) = &doc.hex_bytes {
            let start = offset.min(bytes.len());
            let end = (start + len.min(1024 * 1024)).min(bytes.len());
            Ok((bytes[start..end].to_vec(), bytes.len()))
        } else {
            let text = doc.buffer.full_text();
            let raw = text.as_bytes();
            let start = offset.min(raw.len());
            let end = (start + len.min(1024 * 1024)).min(raw.len());
            Ok((raw[start..end].to_vec(), raw.len()))
        }
    }

    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
        self.core.lock().unwrap().blobs.get(sha256).cloned()
    }

    fn upload_buffer_image(
        &self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        let (doc_path, uploads_dir) = {
            let core = self.core.lock().unwrap();
            let doc = core.docs.get(&buf_id).ok_or((
                ErrorCode::BufferNotFound,
                format!("buffer {buf_id} not found"),
            ))?;
            if !core.is_allowed(doc) {
                return Err((ErrorCode::Forbidden, "buffer is private".into()));
            }
            if doc.read_only {
                return Err((
                    ErrorCode::ReadOnlyOrNarrowed,
                    format!("buffer {} is read-only", doc.name),
                ));
            }
            let uploads_dir = core
                .uploads_dir_override
                .clone()
                .unwrap_or_else(|| crate::multiplexer::multiplexer_cache_dir().join("uploads"));
            (doc.path.clone(), uploads_dir)
        };
        let resp = validate_and_place_buffer_image(
            doc_path.as_deref(),
            crate::prose::image::DEFAULT_PROSE_IMAGE_DIR,
            &uploads_dir,
            filename,
            bytes,
        )?;
        let mut core = self.core.lock().unwrap();
        insert_blob_bounded(&mut core.blobs, resp.sha256.clone(), bytes.to_vec(), 64);
        Ok(resp)
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TextEdit {
                buf_id,
                base_rev,
                client_op_id,
                edits,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a text buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(rebased) = doc.rev_log.rebase_edits(base_rev, &edits, client_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ResyncRequired,
                        message: "revision outside history window".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &rebased);
                if let Some((_, hl)) = doc.highlighter.as_mut() {
                    hl.set_text(doc.buffer.rope());
                }
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, applied.clone(), inverse);
                let hl_msg = self.hub.has_syntax_highlight_subscribers(buf_id).then(|| {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    build_daemon_syntax_highlights(doc, rev, 0, end)
                });
                let is_prose = matches!(
                    doc.major_mode.as_str(),
                    "prose-mode" | "prose" | "writer-mode" | "writer"
                );
                let maybe_img_edit = is_prose
                    && applied
                        .iter()
                        .any(|e| e.text.contains("![") || e.text.contains(')'));
                let prose_dec = if maybe_img_edit {
                    let text = doc.buffer.full_text();
                    let doc_path = doc.path.clone();
                    let prose_images =
                        collect_daemon_prose_images(&text, doc_path.as_deref(), &mut core.blobs);
                    Some(DecorationState {
                        prose_images,
                        ..Default::default()
                    })
                } else {
                    None
                };
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::TextDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        edits: applied.clone(),
                    },
                );
                if let Some(dec) = prose_dec.clone() {
                    self.hub.broadcast_to_subscribers_except(
                        buf_id,
                        Some(client_id),
                        ServerMsg::DecorationsDelta {
                            buf_id,
                            rev,
                            decorations: Box::new(dec),
                        },
                    );
                }
                if let Some(hl) = hl_msg.clone() {
                    self.hub
                        .broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
                }
                let mut reply = vec![ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    edits: applied,
                }];
                if let Some(dec) = prose_dec {
                    reply.push(ServerMsg::DecorationsDelta {
                        buf_id,
                        rev,
                        decorations: Box::new(dec),
                    });
                }
                if let Some(hl) = hl_msg
                    && self.hub.client_allows_syntax_highlights(client_id)
                {
                    reply.push(hl);
                }
                reply
            }
            ClientMsg::TextUndo { buf_id, redo } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text || doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: if redo {
                            "buffer cannot be redone".into()
                        } else {
                            "buffer cannot be undone".into()
                        },
                        client_op_id: None,
                    }];
                }
                let prepared = if redo {
                    doc.rev_log.prepare_selective_redo(client_id)
                } else {
                    doc.rev_log.prepare_selective_undo(client_id)
                };
                let Some(edits) = prepared else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: if redo {
                            "no recent undo to redo".into()
                        } else {
                            "no recent edit to undo".into()
                        },
                        client_op_id: None,
                    }];
                };
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &edits);
                if let Some((_, hl)) = doc.highlighter.as_mut() {
                    hl.set_text(doc.buffer.rope());
                }
                doc.modified = true;
                let rev = if redo {
                    doc.rev_log.push_redo(client_id, applied.clone(), inverse)
                } else {
                    doc.rev_log.push_undo(client_id, applied.clone(), inverse)
                };
                let hl_msg = self.hub.has_syntax_highlight_subscribers(buf_id).then(|| {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    build_daemon_syntax_highlights(doc, rev, 0, end)
                });
                drop(core);

                let delta = ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: None,
                    edits: applied,
                };
                self.hub
                    .broadcast_to_subscribers_except(buf_id, Some(client_id), delta.clone());
                if let Some(hl) = hl_msg.clone() {
                    self.hub
                        .broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
                }
                let mut reply = vec![delta];
                if let Some(hl) = hl_msg
                    && self.hub.client_allows_syntax_highlights(client_id)
                {
                    reply.push(hl);
                }
                reply
            }
            ClientMsg::UpdateViewport { buf_id, viewport } => {
                let core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if let (
                    BufferKind::Hex,
                    ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    },
                ) = (doc.kind, &viewport)
                {
                    let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                    let start = (*byte_offset).min(bytes.len());
                    let end = (start + (*byte_len).min(256 * 1024)).min(bytes.len());
                    return vec![ServerMsg::HexSnapshot {
                        buf_id,
                        rev: doc.rev_log.current_rev(),
                        byte_len: bytes.len(),
                        page_offset: start,
                        bytes_b64: B64.encode(&bytes[start..end]),
                    }];
                }
                if let (
                    BufferKind::Grid,
                    ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    },
                ) = (doc.kind, viewport)
                    && let Some(grid) = doc.grid.as_deref()
                {
                    return vec![ServerMsg::GridSnapshot {
                        buf_id,
                        rev: doc.rev_log.current_rev(),
                        meta: grid.meta(doc.modified, doc.read_only),
                        window: grid.viewport_data(sheet, row_start, row_end, col_start, col_end),
                    }];
                }
                vec![]
            }
            ClientMsg::TermResize { buf_id, cols, rows } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let resize_op = {
                    let mut core = self.core.lock().unwrap();
                    let policy = core.resize_policy;
                    let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                    if !allowed {
                        return vec![];
                    }
                    core.docs
                        .get_mut(&buf_id)
                        .and_then(|d| d.terminal.as_mut())
                        .and_then(|term| {
                            term.resize_tracker
                                .on_remote_resize(policy, client_id, cols, rows)
                                .map(|(c, r)| (term.session.clone(), c as usize, r as usize))
                        })
                };
                // Resize outside `self.core` lock: `TerminalSession::resize` broadcasts
                // `DidUpdate` synchronously to our observer, which locks `self.core`.
                if let Some((session, target_c, target_r)) = resize_op {
                    session.resize(target_c, target_r, target_c * 8, target_r * 16);
                }
                vec![]
            }
            ClientMsg::TermPaste { buf_id, text } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                if !text.is_empty() {
                    let (session, resize_op) = {
                        let mut core = self.core.lock().unwrap();
                        let policy = core.resize_policy;
                        let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                        if allowed {
                            match core
                                .docs
                                .get_mut(&buf_id)
                                .and_then(|d| d.terminal.as_mut())
                            {
                                Some(t) => {
                                    t.record_paste_text(&text);
                                    let resize = t
                                        .resize_tracker
                                        .on_remote_interaction(policy, client_id)
                                        .map(|(c, r)| (t.session.clone(), c as usize, r as usize));
                                    (Some(t.session.clone()), resize)
                                }
                                None => (None, None),
                            }
                        } else {
                            (None, None)
                        }
                    };
                    if let Some((rsess, c, r)) = resize_op {
                        rsess.resize(c, r, c * 8, r * 16);
                    }
                    if let Some(session) = session {
                        session.send_paste(&text);
                    }
                }
                vec![]
            }
            ClientMsg::TermMouse {
                buf_id,
                button,
                kind,
                col,
                row,
                modifiers,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                if let Some((btn, ev, mods)) = wire_mouse_to_rustty(button, kind, modifiers) {
                    let (session, resize_op) = {
                        let mut core = self.core.lock().unwrap();
                        let policy = core.resize_policy;
                        let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                        if allowed {
                            match core
                                .docs
                                .get_mut(&buf_id)
                                .and_then(|d| d.terminal.as_mut())
                            {
                                Some(t) => {
                                    let resize = (ev == rustty::MouseEventKind::Press)
                                        .then(|| {
                                            t.resize_tracker
                                                .on_remote_interaction(policy, client_id)
                                                .map(|(c, r)| {
                                                    (t.session.clone(), c as usize, r as usize)
                                                })
                                        })
                                        .flatten();
                                    (Some(t.session.clone()), resize)
                                }
                                None => (None, None),
                            }
                        } else {
                            (None, None)
                        }
                    };
                    if let Some((rsess, c, r)) = resize_op {
                        rsess.resize(c, r, c * 8, r * 16);
                    }
                    if let Some(session) = session {
                        session.send_mouse(btn, ev, col, row, mods);
                    }
                }
                vec![]
            }
            ClientMsg::TermFocus { buf_id, focused } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let (session, resize_op) = {
                    let mut core = self.core.lock().unwrap();
                    let policy = core.resize_policy;
                    let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                    if allowed {
                        match core
                            .docs
                            .get_mut(&buf_id)
                            .and_then(|d| d.terminal.as_mut())
                        {
                            Some(t) => {
                                let resize = focused
                                    .then(|| {
                                        t.resize_tracker
                                            .on_remote_interaction(policy, client_id)
                                            .map(|(c, r)| {
                                                (t.session.clone(), c as usize, r as usize)
                                            })
                                    })
                                    .flatten();
                                (Some(t.session.clone()), resize)
                            }
                            None => (None, None),
                        }
                    } else {
                        (None, None)
                    }
                };
                if let Some((rsess, c, r)) = resize_op {
                    rsess.resize(c, r, c * 8, r * 16);
                }
                if let Some(session) = session {
                    session.send_focus(focused);
                }
                vec![]
            }
            ClientMsg::TermScroll {
                buf_id,
                req_id,
                display_offset,
            } => {
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let snap = session.snapshot_at_offset(display_offset);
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
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let scrollback_count =
                    session.with_terminal(|t, _| t.active_screen().scrollback.len());
                let matches = if query.is_empty() {
                    Vec::new()
                } else {
                    session
                        .search_matches(&query, case_sensitive)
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
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let (display_offset, output, message) = crate::terminal::prompt_nav_for_session(
                    &session,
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
                let info = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| (t.session.clone(), t.cwd.clone(), core.cwd.clone()))
                };
                let Some((session, term_cwd, fallback_cwd)) = info else {
                    return vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: col,
                        end_col: col,
                        target: None,
                    }];
                };
                let cwd_path = term_cwd.as_deref().map(Path::new);
                let fallback = Path::new(&fallback_cwd);
                match crate::terminal::resolve_link_for_session(
                    &session,
                    cwd_path,
                    row,
                    col,
                    display_offset,
                    fallback,
                ) {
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
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let (term_name, target_dir) = {
                    let core = self.core.lock().unwrap();
                    let chosen_name = name
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_default();
                    let dir = directory
                        .filter(|d| !d.trim().is_empty())
                        .map(|d| resolve_canonical_path(&core.cwd, Path::new(&d)))
                        .filter(|p| p.is_dir())
                        .unwrap_or_else(|| PathBuf::from(&core.cwd));
                    (chosen_name, dir)
                };
                let mut env = HashMap::new();
                env.insert("TERM".into(), "xterm-256color".into());
                env.insert("COLORTERM".into(), "truecolor".into());
                let cmd = rustty::ShellCommand::default_shell(true, Some(target_dir), env, true);
                match SessionCore::spawn_terminal(
                    &self.core,
                    &self.hub,
                    term_name,
                    Some(cmd),
                    80,
                    24,
                ) {
                    Ok(_) => vec![],
                    Err(e) => vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: e,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::GridOp {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(grid) = doc.grid.as_deref_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a grid buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let sheet_count = grid.sheets.len();
                let mut changed_coords: Vec<(usize, usize)> = Vec::new();
                let invalidate_viewport;
                let meta_changed;
                let sheet_idx: usize;

                match op {
                    GridMutation::AddSheet { name } => {
                        grid.sheets.push(HeadlessGridSheet {
                            wb: sheets::Workbook::from_cells(&name, Vec::new()),
                            formulas: sheets::FormulaEngine::new(),
                            formats: sheets::CellFormats::default(),
                        });
                        sheet_idx = grid.sheets.len() - 1;
                        meta_changed = true;
                        invalidate_viewport = true;
                    }
                    GridMutation::DeleteSheet { sheet }
                        if sheet < sheet_count && sheet_count > 1 =>
                    {
                        grid.sheets.remove(sheet);
                        if grid.active_sheet >= grid.sheets.len() {
                            grid.active_sheet = grid.sheets.len() - 1;
                        }
                        sheet_idx = grid.active_sheet;
                        meta_changed = true;
                        invalidate_viewport = true;
                    }
                    other => {
                        let req_sheet = match &other {
                            GridMutation::SetCell { sheet, .. }
                            | GridMutation::ClearRange { sheet, .. }
                            | GridMutation::InsertRows { sheet, .. }
                            | GridMutation::DeleteRows { sheet, .. }
                            | GridMutation::InsertCols { sheet, .. }
                            | GridMutation::DeleteCols { sheet, .. }
                            | GridMutation::SortCol { sheet, .. }
                            | GridMutation::SetCellStyle { sheet, .. }
                            | GridMutation::RenameSheet { sheet, .. } => Some(*sheet),
                            _ => None,
                        };
                        let Some(s) = req_sheet.filter(|&s| s < sheet_count) else {
                            return vec![ServerMsg::Error {
                                code: ErrorCode::InvalidRequest,
                                message: "sheet index out of range or unsupported grid op".into(),
                                client_op_id: Some(client_op_id),
                            }];
                        };
                        sheet_idx = s;
                        let target = &mut grid.sheets[s];
                        let Some(outcome) = apply_grid_sheet_mutation(
                            &mut target.wb,
                            &mut target.formats,
                            0,
                            other,
                            |input| {
                                if input.starts_with('=') && input.len() > 1 {
                                    sheets::formula::engine::store_formula(input)
                                } else {
                                    input.to_string()
                                }
                            },
                        ) else {
                            return vec![ServerMsg::Error {
                                code: ErrorCode::InvalidRequest,
                                message: "sheet index out of range or unsupported grid op".into(),
                                client_op_id: Some(client_op_id),
                            }];
                        };
                        changed_coords = outcome.changed_coords;
                        invalidate_viewport = outcome.invalidate_viewport;
                        meta_changed = outcome.meta_changed;
                    }
                }

                grid.recalc_sheet(sheet_idx, &changed_coords, invalidate_viewport);
                let mut report_coords = changed_coords;
                if !invalidate_viewport {
                    for pos in grid.sheets[sheet_idx].formulas.positions() {
                        if !report_coords.contains(&pos) {
                            report_coords.push(pos);
                        }
                    }
                }
                let updated_cells: Vec<WireGridCell> = if invalidate_viewport {
                    Vec::new()
                } else {
                    report_coords
                        .into_iter()
                        .map(|(r, c)| grid.wire_cell(sheet_idx, r, c))
                        .collect()
                };
                doc.modified = true;
                let meta = meta_changed.then(|| grid.meta(doc.modified, doc.read_only));
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                let delta = GridAppliedDelta {
                    sheet: sheet_idx,
                    cells: updated_cells,
                    meta,
                    invalidate_viewport,
                };
                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::GridDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        delta: delta.clone(),
                    },
                );
                vec![ServerMsg::GridDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    delta,
                }]
            }
            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let decoded = match op.decode_checked(MAX_EDIT_BYTES) {
                    Ok(d) => d,
                    Err((code, message)) => {
                        return vec![ServerMsg::Error {
                            code,
                            message,
                            client_op_id: Some(client_op_id),
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Hex {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(bytes) = doc.hex_bytes.as_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                decoded.apply_to_vec(bytes);
                let new_len = bytes.len();
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::HexDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        op: op.clone(),
                        new_len,
                    },
                );
                vec![ServerMsg::HexDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    op,
                    new_len,
                }]
            }
            ClientMsg::OpenFile { path } => {
                if !perms.can_open_files {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "cannot open files".into(),
                        client_op_id: None,
                    }];
                }
                let (cwd, exclude_patterns) = {
                    let core = self.core.lock().unwrap();
                    (core.cwd.clone(), core.exclude_patterns.clone())
                };
                let abs = resolve_canonical_path(&cwd, Path::new(&path));
                let abs_str = abs.to_string_lossy();
                let basename = abs
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| abs_str.to_string());
                if is_excluded_buffer(&basename, Some(&abs_str), &exclude_patterns)
                    || is_excluded_buffer(&basename, Some(&path), &exclude_patterns)
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: format!("path '{path}' matches sensitive exclusion pattern"),
                        client_op_id: None,
                    }];
                }
                // Check if already open before doing disk I/O.
                if let Some(existing) = self
                    .core
                    .lock()
                    .unwrap()
                    .docs
                    .values()
                    .find(|d| d.path.as_deref() == Some(abs.as_path()))
                    .map(SessionCore::summary_of)
                {
                    return vec![ServerMsg::BufferAdded { summary: existing }];
                }
                let bytes = match read_daemon_file_checked(&abs) {
                    Ok(b) => b,
                    Err(e) => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: e,
                            client_op_id: None,
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let id = core.insert_loaded_file(abs, bytes);
                let summary = SessionCore::summary_of(&core.docs[&id]);
                drop(core);
                self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                vec![]
            }
            ClientMsg::SaveBuffer { buf_id } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                self.save_daemon_buffer(buf_id, None)
            }
            ClientMsg::SaveBufferAs { buf_id, path } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                self.save_daemon_buffer(buf_id, Some(&path))
            }
            ClientMsg::KillBuffer { buf_id } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                if core.docs.remove(&buf_id).is_some() {
                    drop(core);
                    self.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
                }
                vec![]
            }
            ClientMsg::RenameBuffer { buf_id, name } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "empty buffer name".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                if core
                    .docs
                    .iter()
                    .any(|(&id, d)| id != buf_id && d.name == trimmed)
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("buffer name `{trimmed}' is in use"),
                        client_op_id: None,
                    }];
                }
                let summary = if let Some(doc) = core.docs.get_mut(&buf_id) {
                    doc.name = trimmed.to_string();
                    if let Some(term) = doc.terminal.as_mut() {
                        term.auto_rename = false;
                    }
                    Some(SessionCore::summary_of(doc))
                } else {
                    None
                };
                drop(core);
                if let Some(summary) = summary {
                    self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
                }
                vec![]
            }
            ClientMsg::ListDirectory { req_id, path } => {
                let (cwd, exclude) = {
                    let core = self.core.lock().unwrap();
                    (core.cwd.clone(), core.exclude_patterns.clone())
                };
                let dir_path = path
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(cwd));
                match crate::multiplexer::list_directory_entries(&dir_path, &exclude) {
                    Ok((resolved_path, entries)) => vec![ServerMsg::DirectoryListing {
                        req_id,
                        path: resolved_path,
                        entries,
                    }],
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::ListCommands { req_id, .. } => vec![ServerMsg::CommandList {
                req_id,
                commands: Vec::new(),
            }],
            ClientMsg::RequestHighlights {
                buf_id,
                start_byte,
                end_byte,
            } => {
                let core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let rev = doc.rev_log.current_rev();
                let capped_end = end_byte.min(start_byte.saturating_add(MAX_REQUEST_HIGHLIGHT_BYTES));
                vec![build_daemon_syntax_highlights(
                    doc, rev, start_byte, capped_end,
                )]
            }
            ClientMsg::OpenMagit { .. } => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message:
                    "remote magit requires a GUI Macros host (not supported by headless --serve daemon)"
                        .into(),
                client_op_id: None,
            }],
            _ => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "operation not supported by headless multiplexer daemon".into(),
                client_op_id: None,
            }],
        }
    }

    fn handle_term_input(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        if !perms.can_edit || bytes.is_empty() {
            return;
        }
        let (session, resize_op, renamed_summary) = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
            if allowed {
                let (session, resize, changed) =
                    match core.docs.get_mut(&buf_id).and_then(|d| d.terminal.as_mut()) {
                        Some(t) => {
                            let changed = t.record_input_bytes(bytes);
                            let resize = t
                                .resize_tracker
                                .on_remote_interaction(policy, client_id)
                                .map(|(c, r)| (t.session.clone(), c as usize, r as usize));
                            (Some(t.session.clone()), resize, changed)
                        }
                        None => (None, None, false),
                    };
                let renamed = if changed {
                    maybe_rename_terminal_locked(&mut core, buf_id)
                } else {
                    None
                };
                (session, resize, renamed)
            } else {
                (None, None, None)
            }
        };
        if let Some((rsess, c, r)) = resize_op {
            rsess.resize(c, r, c * 8, r * 16);
        }
        if let Some(session) = session {
            session.send_bytes(bytes.to_vec());
        }
        if let Some(summary) = renamed_summary {
            self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
    }

    fn on_client_unsubscribed(&self, client_id: ClientId, buf_id: BufferId) {
        let resize_op = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            core.docs
                .get_mut(&buf_id)
                .and_then(|d| d.terminal.as_mut())
                .and_then(|term| {
                    term.resize_tracker
                        .on_remote_leave(policy, client_id)
                        .map(|(c, r)| (term.session.clone(), c as usize, r as usize))
                })
        };
        if let Some((session, c, r)) = resize_op {
            session.resize(c, r, c * 8, r * 16);
        }
    }

    fn on_client_suspended(&self, client_id: ClientId) {
        self.on_client_disconnected(client_id);
    }

    fn on_client_disconnected(&self, client_id: ClientId) {
        let pending_resizes: Vec<(Arc<rustty::TerminalSession>, usize, usize)> = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            let mut resizes = Vec::new();
            for doc in core.docs.values_mut() {
                if let Some(term) = doc.terminal.as_mut()
                    && let Some((c, r)) = term.resize_tracker.on_remote_leave(policy, client_id)
                {
                    resizes.push((term.session.clone(), c as usize, r as usize));
                }
            }
            resizes
        };
        for (session, c, r) in pending_resizes {
            session.resize(c, r, c * 8, r * 16);
        }
    }

    fn log(&self, line: String) {
        eprintln!("[macros-multiplexer] {line}");
    }
}
