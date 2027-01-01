//! Host text edit application, command discovery, and origin-tagged selective undo/redo.

use super::*;

impl Editor {
    pub(super) fn multiplexer_apply_text_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        incoming: &[ByteEdit],
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        // Validate permissions + narrow + read-only + rebase edits under lock.
        let rebased = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: Some(client_op_id),
                }];
            };
            let mut sync = sync_arc.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: Some(client_op_id),
                }];
            }
            if doc.read_only {
                return vec![ServerMsg::Error {
                    code: ErrorCode::ReadOnlyOrNarrowed,
                    message: format!("buffer {} is read-only", doc.name),
                    client_op_id: Some(client_op_id),
                }];
            }
            let Some(rebased) = sync
                .buf_state(buf_id)
                .rev_log
                .rebase_edits(base_rev, incoming, client_id)
            else {
                // Base revision fell off the ring — send error + fresh snapshot.
                let mut out = vec![ServerMsg::Error {
                    code: ErrorCode::ResyncRequired,
                    message: "stale base_rev; resyncing snapshot".into(),
                    client_op_id: Some(client_op_id),
                }];
                let rev = sync.current_rev(buf_id);
                let meta = build_text_meta(doc);
                let dec = self.build_decorations(doc, &mut sync);
                out.push(ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text: doc.buffer.full_text(),
                    meta: Box::new(meta),
                    decorations: Box::new(dec),
                });
                return out;
            };
            if let Some(narrow) = &doc.narrow {
                for e in &rebased {
                    if e.start < narrow.start || e.end > narrow.end {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::ReadOnlyOrNarrowed,
                            message: "edit falls outside buffer narrowing".into(),
                            client_op_id: Some(client_op_id),
                        }];
                    }
                }
            }
            rebased
        };

        // Apply directly to the target document (active OR inactive!) without
        // disturbing the host user's active buffer or pane focus.
        sync_arc.lock().unwrap().suppress_host_broadcast = true;
        let (applied, inverse) = self.apply_document_text_edits(buf_id, &rebased);
        sync_arc.lock().unwrap().suppress_host_broadcast = false;

        let rev = sync_arc.lock().unwrap().buf_state(buf_id).rev_log.push(
            client_id,
            applied.clone(),
            inverse,
        );

        let prose_dec = if let Some(doc) = self.doc_by_id(buf_id)
            && (doc.prose.is_some() || is_prose_major_mode(doc.modes.major()))
        {
            let mut sync = sync_arc.lock().unwrap();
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

        hub.broadcast_to_subscribers_except(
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
            hub.broadcast_to_subscribers_except(
                buf_id,
                Some(client_id),
                ServerMsg::DecorationsDelta {
                    buf_id,
                    rev,
                    decorations: Box::new(dec),
                },
            );
        }
        let hl_msg = if hub.has_syntax_highlight_subscribers(buf_id) {
            self.doc_by_id(buf_id).map(|doc| {
                let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                build_syntax_highlights_for_doc(doc, buf_id, rev, 0, end)
            })
        } else {
            None
        };
        if let Some(hl) = hl_msg.clone() {
            hub.broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
        }
        cx.notify();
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
            && hub.client_allows_syntax_highlights(client_id)
        {
            reply.push(hl);
        }
        reply
    }

    pub(super) fn multiplexer_list_commands(
        &self,
        buf_id: Option<BufferId>,
        query: Option<&str>,
    ) -> Vec<WireCommandInfo> {
        let mut mode_keys: HashMap<String, (String, String)> = HashMap::new();
        if let Some(id) = buf_id
            && let Some(doc) = self.doc_by_id(id)
            && self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
        {
            let mut mode_names: Vec<&str> = Vec::new();
            if let Some(special) = doc.special.as_deref() {
                mode_names.push(special);
            }
            for name in doc.modes.resolution_order_with(self.keymap.global_minors()) {
                if !mode_names.contains(&name) {
                    mode_names.push(name);
                }
            }
            for mode in mode_names {
                if let Some(bindings) = self.keymap.mode_bindings(mode) {
                    let mut pairs: Vec<(&String, &String)> = bindings.iter().collect();
                    pairs.sort_by_key(|(k, _)| *k);
                    for (seq, expr) in pairs {
                        let trimmed = expr.trim();
                        if let Some(inner) = trimmed
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .map(str::trim)
                            && !inner.is_empty()
                            && !inner.contains(char::is_whitespace)
                        {
                            mode_keys
                                .entry(inner.to_string())
                                .or_insert_with(|| (seq.clone(), mode.to_string()));
                        }
                    }
                }
            }
        }

        let scheme_docs: HashMap<&str, &str> = crate::runtime::builtin_docs()
            .iter()
            .map(|d| (d.name.as_str(), d.doc.as_str()))
            .collect();
        let lookup_doc = |name: &str| -> Option<String> {
            crate::script::rust_doc(name)
                .or_else(|| scheme_docs.get(name).copied())
                .map(|s| s.lines().next().unwrap_or(s).trim().to_string())
                .filter(|s| !s.is_empty())
        };

        let mut names: HashSet<String> = self.script.command_names().iter().cloned().collect();
        for cmd in self.script.registered_commands() {
            names.insert(cmd);
        }
        for cmd in mode_keys.keys() {
            names.insert(cmd.clone());
        }

        let q = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut out: Vec<WireCommandInfo> = names
            .into_iter()
            .filter_map(|name| {
                let doc = lookup_doc(&name);
                let (key, mode) = match mode_keys.get(&name) {
                    Some((k, m)) => (Some(k.clone()), Some(m.clone())),
                    None => (None, None),
                };
                if let Some(ref q) = q {
                    let matches_name = name.to_ascii_lowercase().contains(q);
                    let matches_doc = doc
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(q));
                    let matches_key = key
                        .as_deref()
                        .is_some_and(|k| k.to_ascii_lowercase().contains(q));
                    if !matches_name && !matches_doc && !matches_key {
                        return None;
                    }
                }
                Some(WireCommandInfo {
                    name,
                    doc,
                    key,
                    mode,
                })
            })
            .collect();

        // When searching, rank exact/prefix name matches first; otherwise put mode-bound
        // commands first (contextual mobile toolbar), then alphabetical.
        out.sort_by(|a, b| {
            if let Some(ref q) = q {
                let rank = |name: &str| -> u8 {
                    let lower = name.to_ascii_lowercase();
                    if lower == *q {
                        0
                    } else if lower.starts_with(q.as_str()) {
                        1
                    } else if lower.contains(q.as_str()) {
                        2
                    } else {
                        3
                    }
                };
                rank(&a.name)
                    .cmp(&rank(&b.name))
                    .then_with(|| b.key.is_some().cmp(&a.key.is_some()))
                    .then_with(|| a.name.cmp(&b.name))
            } else {
                b.key
                    .is_some()
                    .cmp(&a.key.is_some())
                    .then_with(|| a.name.cmp(&b.name))
            }
        });
        out.truncate(500);
        out
    }

    pub(super) fn multiplexer_apply_selective_undo_or_redo(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        redo: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let edits = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return Vec::new();
            };
            let mut sync = sync_arc.lock().unwrap();
            if !sync.is_buffer_allowed(doc) || doc.read_only {
                return Vec::new();
            }
            let prepared = if redo {
                sync.buf_state(buf_id)
                    .rev_log
                    .prepare_selective_redo(client_id)
            } else {
                sync.buf_state(buf_id)
                    .rev_log
                    .prepare_selective_undo(client_id)
            };
            let Some(edits) = prepared else {
                return Vec::new();
            };
            if let Some(narrow) = &doc.narrow {
                for e in &edits {
                    if e.start < narrow.start || e.end > narrow.end {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::ReadOnlyOrNarrowed,
                            message: if redo {
                                "redo falls outside buffer narrowing".into()
                            } else {
                                "undo falls outside buffer narrowing".into()
                            },
                            client_op_id: None,
                        }];
                    }
                }
            }
            edits
        };

        sync_arc.lock().unwrap().suppress_host_broadcast = true;
        let (applied, inverse) = self.apply_document_text_edits(buf_id, &edits);
        sync_arc.lock().unwrap().suppress_host_broadcast = false;

        let rev = {
            let mut sync = sync_arc.lock().unwrap();
            let log = &mut sync.buf_state(buf_id).rev_log;
            if redo {
                log.push_redo(client_id, applied.clone(), inverse)
            } else {
                log.push_undo(client_id, applied.clone(), inverse)
            }
        };

        hub.broadcast_to_subscribers(
            buf_id,
            ServerMsg::TextDelta {
                buf_id,
                rev,
                origin_client: client_id,
                ack_client_op: None,
                edits: applied,
            },
        );
        self.multiplexer_host_broadcast_highlights(buf_id);
        cx.notify();
        Vec::new()
    }

    /// Mutate `Document` `buf_id` in place whether it is `self.active` or inside
    /// `self.inactive`, keeping rope, highlighter, overlays, cursor, markers,
    /// panes, and narrowing consistent without ever switching active buffers.
    fn apply_document_text_edits(
        &mut self,
        buf_id: BufferId,
        edits: &[ByteEdit],
    ) -> (Vec<ByteEdit>, Vec<ByteEdit>) {
        let is_active = self.active.id == buf_id;
        let doc_name = match self.doc_by_id(buf_id) {
            Some(d) => d.name.clone(),
            None => return (Vec::new(), Vec::new()),
        };
        let mut applied = Vec::with_capacity(edits.len());
        let mut inverse = Vec::with_capacity(edits.len());

        if let Some(doc) = self.doc_by_id_mut(buf_id) {
            for e in edits {
                let len = doc.buffer.len();
                let s = doc.buffer.snap(e.start.min(len));
                let old_end = doc.buffer.snap(e.end.min(len)).max(s);
                let range: Range<usize> = s..old_end;
                let removed = doc.buffer.slice_to_string(range.clone());

                let positions = doc.highlighter.is_some().then(|| {
                    (
                        s,
                        old_end,
                        doc.buffer.point_at(s),
                        doc.buffer.point_at(old_end),
                    )
                });
                let removed_newlines =
                    doc.buffer.line_index_at_byte(old_end) - doc.buffer.line_index_at_byte(s);

                doc.buffer.replace(range, &e.text);
                doc.modified = true;

                let applied_edit = ByteEdit::new(s, old_end, e.text.clone());
                doc.selected_range = crate::multiplexer::ot::transform_pos(
                    doc.selected_range.start,
                    &applied_edit,
                    true,
                )
                    ..crate::multiplexer::ot::transform_pos(
                        doc.selected_range.end,
                        &applied_edit,
                        true,
                    );

                if let Some(narrow) = &mut doc.narrow {
                    let d = applied_edit.delta();
                    narrow.end = (narrow.end as isize + d).max(narrow.start as isize) as usize;
                }

                let line_delta = e.text.matches('\n').count() as isize - removed_newlines as isize;
                let start_line = doc.buffer.byte_to_position(s).0;
                doc.overlays.adjust_for_edit(
                    s,
                    old_end,
                    e.text.len(),
                    line_delta,
                    start_line,
                    false,
                );

                if let Some((start_byte, old_end_byte, start_point, old_end_point)) = positions {
                    let new_end_byte = start_byte + e.text.len();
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

                let new_end = s + e.text.len();
                applied.push(applied_edit);
                inverse.push(ByteEdit::new(s, new_end, removed));
            }
        }

        // Keep other panes viewing this buffer (and active markers/Vim/Emacs positions) in sync.
        let new_doc_len = self.doc_by_id(buf_id).map(|d| d.buffer.len()).unwrap_or(0);
        for edit in &applied {
            for pane in self.panes.iter_mut().filter(|p| p.buffer == doc_name) {
                pane.point =
                    crate::multiplexer::ot::transform_pos(pane.point, edit, true).min(new_doc_len);
            }
            if is_active {
                self.script
                    .adjust_markers(edit.start, edit.end, edit.text.len());
                self.shift_vim_positions(edit.start, edit.end, edit.text.len());
                self.emacs_shift_positions(edit.start, edit.end, edit.text.len());
            }
        }

        if is_active {
            self.lines.clear();
        }
        // Keep host language servers in sync with remote edits.
        if let Some((uri, text)) = self
            .doc_by_id(buf_id)
            .map(|d| (document_uri(d), d.buffer.full_text()))
        {
            self.lsp_sync_document(&uri, &text);
        }
        inverse.reverse();
        (applied, inverse)
    }

    // ── Grid mutations by BufferId + formula recalc ─────────────────────────
}
