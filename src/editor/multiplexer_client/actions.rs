//! Client-to-host text, grid, hex, terminal, magit, and upload actions.

use super::*;

impl Editor {
    /// Called by `apply_tracked_replace` when the local user edits a remote Text buffer.
    /// Uses single-in-flight Jupiter OT: at most one unacknowledged `TextEdit` is
    /// in flight per buffer; additional edits accumulate in `pending` and flush on ACK.
    pub(in crate::editor) fn multiplexer_client_on_local_text_edit(
        &mut self,
        doc_id: BufferId,
        start: usize,
        old_end: usize,
        inserted: &str,
    ) {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return;
        };
        if remote.suppress_send || remote.kind != BufferKind::Text || remote.disconnected {
            return;
        }
        let alias = remote.host_alias.clone();
        let remote_buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let has_inflight = remote.inflight.is_some();
        let edit = ByteEdit::new(start, old_end, inserted);

        if has_inflight {
            if let Some(doc_mut) = self.doc_by_id_mut(doc_id)
                && let Some(r) = doc_mut.remote.as_deref_mut()
            {
                r.pending.push(edit);
            }
            return;
        }

        let op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(doc_mut) = self.doc_by_id_mut(doc_id)
            && let Some(r) = doc_mut.remote.as_deref_mut()
        {
            r.inflight = Some((op_id, vec![edit.clone()]));
        }
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TextEdit {
                buf_id: remote_buf_id,
                base_rev,
                client_op_id: op_id,
                edits: vec![edit],
            });
        }
    }

    /// Forward a keystroke in a remote Special buffer to the host as `SpecialAction`.
    /// Returns `true` if handled (the active buffer is a remote Special buffer).
    pub(in crate::editor) fn multiplexer_client_handle_special_key(&mut self, chord: &str) -> bool {
        let Some(remote) = self.active.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Special {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let point = self.point();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::SpecialAction {
                buf_id,
                point,
                action: SpecialInput::Key {
                    chord: chord.to_string(),
                },
            });
            return true;
        }
        false
    }

    /// Forward a Grid mutation from the local client to the remote host.
    #[allow(dead_code)]
    pub(crate) fn multiplexer_client_send_grid_op(
        &mut self,
        doc_id: BufferId,
        op: GridMutation,
    ) -> bool {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return false;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Grid {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let client_op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::GridOp {
                buf_id,
                base_rev,
                client_op_id,
                op,
            });
            return true;
        }
        false
    }

    /// Forward a Hex mutation from the local client to the remote host.
    #[allow(dead_code)]
    pub(crate) fn multiplexer_client_send_hex_edit(
        &mut self,
        doc_id: BufferId,
        op: HexMutation,
    ) -> bool {
        let Some(doc) = self.doc_by_id(doc_id) else {
            return false;
        };
        let Some(remote) = doc.remote.as_deref() else {
            return false;
        };
        if remote.kind != BufferKind::Hex {
            return false;
        }
        let alias = remote.host_alias.clone();
        let buf_id = remote.remote_buf_id;
        let base_rev = remote.rev;
        let client_op_id = self.multiplexer_clients.alloc_op_id();
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::HexEdit {
                buf_id,
                base_rev,
                client_op_id,
                op,
            });
            return true;
        }
        false
    }

    /// Forward raw key bytes to a remote terminal (`BIN_TAG_TERM_INPUT`),
    /// clearing any local selection and snapping back from scrollback.
    pub(in crate::editor) fn multiplexer_client_send_term_input(
        &mut self,
        term_id: u64,
        bytes: Vec<u8>,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return false;
        };
        let was_scrolled = rt.display_offset > 0;
        rt.selection_clear();
        rt.display_offset = 0;
        rt.latest_scroll_req_id = None;
        rt.scrolled_lines = None;
        rt.scrolled_prompt_marks.clear();
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            if was_scrolled {
                conn.handle.send(ClientMsg::TermScroll {
                    buf_id: remote_buf_id,
                    req_id: 0,
                    display_offset: 0,
                });
            }
            conn.handle.send_term_input(remote_buf_id, bytes);
            return true;
        }
        false
    }

    /// Forward pasted text to a remote terminal, using `ClientMsg::TermPaste`
    /// when the host supports it so the host PTY wraps the text in bracketed
    /// paste markers (Mode 2004) when active, and falling back to raw bytes on
    /// older hosts.
    pub(in crate::editor) fn multiplexer_client_send_term_paste(
        &mut self,
        term_id: u64,
        text: String,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return false;
        };
        rt.selection_clear();
        rt.display_offset = 0;
        rt.latest_scroll_req_id = None;
        rt.scrolled_lines = None;
        rt.scrolled_prompt_marks.clear();
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            let supports_paste = conn
                .session
                .as_ref()
                .is_some_and(|s| s.capabilities.iter().any(|c| c == "term_paste"));
            if supports_paste {
                conn.handle.send(ClientMsg::TermPaste {
                    buf_id: remote_buf_id,
                    text,
                });
            } else {
                conn.handle
                    .send_term_input(remote_buf_id, text.into_bytes());
            }
            return true;
        }
        false
    }

    /// Forward a pointer event into a remote terminal when mouse tracking is active.
    pub(in crate::editor) fn multiplexer_client_send_term_mouse(
        &self,
        term_id: u64,
        button: rustty::MouseButton,
        kind: rustty::MouseEventKind,
        col: usize,
        row: usize,
        modifiers: rustty::KeyModifiers,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        if rt.exited || rt.snapshot.modes.mouse_tracking == 0 {
            return false;
        }
        let Some(conn) = self.multiplexer_clients.connections.get(&rt.host_alias) else {
            return false;
        };
        let (btn, ev, mods) = rustty_mouse_to_wire(button, kind, modifiers);
        conn.handle.send(ClientMsg::TermMouse {
            buf_id: rt.remote_buf_id,
            button: btn,
            kind: ev,
            col,
            row,
            modifiers: mods,
        });
        true
    }

    /// Forward focus in/out (`CSI I` / `CSI O`) to a remote terminal when Mode 1004 is enabled.
    pub(in crate::editor) fn multiplexer_client_send_term_focus(
        &self,
        term_id: u64,
        focused: bool,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        if rt.exited || !rt.snapshot.modes.focus_events {
            return false;
        }
        let Some(conn) = self.multiplexer_clients.connections.get(&rt.host_alias) else {
            return false;
        };
        conn.handle.send(ClientMsg::TermFocus {
            buf_id: rt.remote_buf_id,
            focused,
        });
        true
    }

    /// Scroll a remote terminal's per-client viewport by `delta` lines (positive = older).
    pub(in crate::editor) fn multiplexer_client_scroll_term(
        &mut self,
        term_id: u64,
        delta: i32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let max_off = rt.snapshot.scrollback_count;
        let next =
            (rt.display_offset as isize + delta as isize).clamp(0, max_off as isize) as usize;
        self.multiplexer_client_set_term_offset(term_id, next, cx);
        true
    }

    /// Set a remote terminal's per-client `display_offset`, requesting rows from the host when > 0.
    pub(in crate::editor) fn multiplexer_client_set_term_offset(
        &mut self,
        term_id: u64,
        offset: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return;
        };
        let prev_offset = rt.display_offset;
        let clamped = offset.min(rt.snapshot.scrollback_count);
        rt.display_offset = clamped;
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        if clamped == 0 {
            rt.latest_scroll_req_id = None;
            rt.scrolled_lines = None;
            rt.scrolled_prompt_marks.clear();
            if prev_offset != 0
                && let Some(conn) = self.multiplexer_clients.connections.get(&host_alias)
            {
                conn.handle.send(ClientMsg::TermScroll {
                    buf_id: remote_buf_id,
                    req_id: 0,
                    display_offset: 0,
                });
            }
            cx.notify();
            return;
        }
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) {
            rt.latest_scroll_req_id = Some(req_id);
        }
        self.multiplexer_clients
            .pending_term_scrolls
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermScroll {
                buf_id: remote_buf_id,
                req_id,
                display_offset: clamped,
            });
        }
        cx.notify();
    }

    /// Request a full scrollback search on a remote terminal.
    pub(in crate::editor) fn multiplexer_client_search_term(
        &mut self,
        term_id: u64,
        query: String,
        case_sensitive: bool,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_searches
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermSearch {
                buf_id: remote_buf_id,
                req_id,
                query,
                case_sensitive,
            });
            return true;
        }
        false
    }

    /// Request OSC 133 prompt navigation (`-1`=prev, `+1`=next, `0`=copy output) on a remote terminal.
    pub(in crate::editor) fn multiplexer_client_prompt_nav_term(
        &mut self,
        term_id: u64,
        direction: i8,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let current_display_offset = rt.display_offset;
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_prompt_navs
            .insert(req_id, term_id);
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermPromptNav {
                buf_id: remote_buf_id,
                req_id,
                direction,
                current_display_offset,
            });
            return true;
        }
        false
    }

    /// Resolve a link at `(row, col)` on a remote terminal (for hover underline or Cmd+Click).
    pub(in crate::editor) fn multiplexer_client_resolve_term_link(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        open_on_resolve: bool,
    ) -> bool {
        let purpose = if open_on_resolve {
            RemoteTermLinkPurpose::Open
        } else {
            RemoteTermLinkPurpose::Hover
        };
        self.multiplexer_client_resolve_term_link_with_purpose(term_id, row, col, purpose)
    }

    /// Resolve a link at `(row, col)` on a remote terminal to populate an open
    /// right-click context menu (`seq`) once the host replies.
    pub(in crate::editor) fn multiplexer_client_resolve_term_link_for_context_menu(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        seq: u64,
    ) -> bool {
        self.multiplexer_client_resolve_term_link_with_purpose(
            term_id,
            row,
            col,
            RemoteTermLinkPurpose::ContextMenu { seq },
        )
    }

    fn multiplexer_client_resolve_term_link_with_purpose(
        &mut self,
        term_id: u64,
        row: usize,
        col: usize,
        purpose: RemoteTermLinkPurpose,
    ) -> bool {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return false;
        };
        let host_alias = rt.host_alias.clone();
        let remote_buf_id = rt.remote_buf_id;
        let display_offset = rt.display_offset;
        if purpose == RemoteTermLinkPurpose::Hover {
            if self.multiplexer_clients.last_hover_link_query
                == Some((term_id, row, col, display_offset))
            {
                return true;
            }
            self.multiplexer_clients.last_hover_link_query =
                Some((term_id, row, col, display_offset));
        } else if purpose == RemoteTermLinkPurpose::Open {
            self.multiplexer_clients.last_hover_link_query =
                Some((term_id, row, col, display_offset));
        }
        let req_id = self.multiplexer_clients.alloc_term_req_id();
        self.multiplexer_clients
            .pending_term_links
            .insert(req_id, (term_id, row, col, purpose));
        if let Some(conn) = self.multiplexer_clients.connections.get(&host_alias) {
            conn.handle.send(ClientMsg::TermResolveLink {
                buf_id: remote_buf_id,
                req_id,
                row,
                col,
                display_offset,
            });
            return true;
        }
        false
    }

    /// Open a resolved `TermLinkTarget` from a remote terminal (URLs open locally;
    /// `file:line:col` paths open on the remote host via `OpenFile` and jump to line/col).
    pub(in crate::editor) fn open_remote_term_link_target(
        &mut self,
        host_alias: &str,
        target: crate::terminal::TermLinkTarget,
        cx: &mut Context<Self>,
    ) {
        match target {
            crate::terminal::TermLinkTarget::Url(url) => self.open_terminal_url(&url, cx),
            crate::terminal::TermLinkTarget::File { path, line, col } => {
                let path_str = path.to_string_lossy().into_owned();
                if let Some(l) = line {
                    self.multiplexer_clients
                        .pending_remote_gotos
                        .insert((host_alias.to_string(), path_str.clone()), (l, col));
                }
                self.multiplexer_open_remote_file(host_alias, &path_str, cx);
                // If already open locally, jump immediately.
                if let Some(l) = line
                    && let Some(r) = self.active.remote.as_deref()
                    && r.host_alias == host_alias
                    && self.active.buffer.len() > 0
                {
                    let matches_open = self
                        .multiplexer_clients
                        .connections
                        .get(host_alias)
                        .and_then(|c| {
                            c.remote_buffers
                                .iter()
                                .find(|b| b.buf_id == r.remote_buf_id)
                        })
                        .is_some_and(|b| b.path.as_deref() == Some(path_str.as_str()));
                    if matches_open {
                        self.multiplexer_clients
                            .pending_remote_gotos
                            .remove(&(host_alias.to_string(), path_str));
                        self.goto_line_column((l, col), cx);
                    }
                }
            }
        }
    }

    /// Resolve the target connected host alias for a remote action (`spawn-terminal`,
    /// `open-magit`), echoing an error and returning `None` if unavailable.
    fn resolve_remote_action_alias(
        &mut self,
        alias: &str,
        prefer_active_doc: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let trimmed = alias.trim();
        let target_alias = if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            let active_doc_alias = self.active.remote.as_deref().map(|r| r.host_alias.clone());
            let focused_alias = self.multiplexer_clients.focused_host.clone();
            let chosen = if prefer_active_doc {
                active_doc_alias.or(focused_alias)
            } else {
                focused_alias.or(active_doc_alias)
            };
            if let Some(a) = chosen {
                a
            } else if let Some(first) = self
                .multiplexer_clients
                .connections
                .values()
                .find(|c| c.connected)
            {
                first.alias.clone()
            } else {
                self.echo("multiplexer: no connected remote host", cx);
                return None;
            }
        };
        let connected = self
            .multiplexer_clients
            .connections
            .get(&target_alias)
            .is_some_and(|c| c.connected);
        if !connected {
            self.echo(
                format!("multiplexer: host '{target_alias}' is not connected"),
                cx,
            );
            return None;
        }
        Some(target_alias)
    }

    /// Resolve the initial directory on `target_alias` from an explicit override,
    /// the active remote terminal's OSC 7 CWD, or the active remote file's parent.
    fn resolve_remote_context_dir(
        &self,
        target_alias: &str,
        directory: Option<String>,
    ) -> Option<String> {
        let conn = self.multiplexer_clients.connections.get(target_alias)?;
        directory
            .filter(|d| !d.trim().is_empty())
            .or_else(|| {
                self.multiplexer_clients
                    .remote_term_for_buffer(&self.active.name)
                    .filter(|rt| rt.host_alias == target_alias)
                    .and_then(|rt| rt.snapshot.cwd.clone())
            })
            .or_else(|| {
                let r = self.active.remote.as_deref()?;
                if r.host_alias != target_alias {
                    return None;
                }
                let path = conn
                    .remote_buffers
                    .iter()
                    .find(|b| b.buf_id == r.remote_buf_id)
                    .and_then(|b| b.path.as_deref())?;
                Path::new(path)
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_string_lossy().into_owned())
            })
    }

    /// Validate that `host_alias` is connected, writable, and advertises at least
    /// one capability in `required_caps` (when the host advertises a non-empty
    /// capability list). Returns `(handle, capabilities)` on success.
    fn validate_remote_upload_connection(
        &mut self,
        host_alias: &str,
        disconnected: bool,
        required_caps: &[&str],
        unsupported_msg: &str,
        cx: &mut Context<Self>,
    ) -> Option<(MultiplexerClientHandle, Vec<String>)> {
        let Some(conn) = self.multiplexer_clients.connections.get(host_alias) else {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return None;
        };
        if !conn.connected || disconnected {
            self.echo(format!("multiplexer: not connected to '{host_alias}'"), cx);
            return None;
        }
        let mut caps = Vec::new();
        if let Some(session) = conn.session.as_ref() {
            if !session.permissions.can_edit {
                self.echo(format!("multiplexer: '{host_alias}' is read-only"), cx);
                return None;
            }
            if !session.capabilities.is_empty()
                && !session
                    .capabilities
                    .iter()
                    .any(|c| required_caps.iter().any(|req| c == req))
            {
                self.echo(unsupported_msg.to_string(), cx);
                return None;
            }
            caps = session.capabilities.clone();
        }
        Some((conn.handle.clone(), caps))
    }

    /// Ask connected remote host `alias` to spawn a new terminal buffer and
    /// automatically switch to it once `BufferAdded` arrives.
    pub(crate) fn multiplexer_spawn_remote_terminal(
        &mut self,
        alias: &str,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(target_alias) = self.resolve_remote_action_alias(alias, false, cx) else {
            return;
        };
        if self
            .multiplexer_clients
            .connections
            .get(&target_alias)
            .and_then(|c| c.session.as_ref())
            .is_some_and(|s| !s.permissions.can_edit)
        {
            self.echo(format!("multiplexer: '{target_alias}' is read-only"), cx);
            return;
        }
        let active_remote_gid = self
            .active_remote_tab_group()
            .filter(|(a, _)| *a == target_alias.as_str())
            .map(|(_, gid)| gid);
        let dir = self
            .resolve_remote_context_dir(&target_alias, directory)
            .or_else(|| {
                let gid = active_remote_gid?;
                self.multiplexer_clients
                    .connections
                    .get(&target_alias)?
                    .remote_tab_groups
                    .iter()
                    .find(|g| g.id == gid)
                    .and_then(|g| g.directory.clone())
                    .filter(|d| !d.trim().is_empty())
            });
        let Some(handle) = self
            .multiplexer_clients
            .connections
            .get(&target_alias)
            .map(|c| c.handle.clone())
        else {
            return;
        };
        *self
            .multiplexer_clients
            .pending_spawn_terminals
            .entry(target_alias.clone())
            .or_insert(0) += 1;
        handle.send(ClientMsg::SpawnTerminal {
            name: None,
            directory: dir,
        });
        self.echo(
            format!("multiplexer: opening terminal on {target_alias}…"),
            cx,
        );
    }

    /// Ask connected remote host `alias` to open Magit for the git repository
    /// enclosing `directory` (or the active remote terminal's live OSC 7 CWD /
    /// active remote file's parent directory / host CWD) and switch to
    /// `alias:*magit*` once advertised.
    pub(crate) fn multiplexer_open_remote_magit(
        &mut self,
        alias: &str,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(target_alias) = self.resolve_remote_action_alias(alias, true, cx) else {
            return;
        };
        if let Some(s) = self
            .multiplexer_clients
            .connections
            .get(&target_alias)
            .and_then(|c| c.session.as_ref())
        {
            if !s.permissions.can_open_files {
                self.echo(format!("multiplexer: '{target_alias}' is read-only"), cx);
                return;
            }
            if !s.capabilities.is_empty() && !s.capabilities.iter().any(|c| c == "magit") {
                self.echo(
                    format!("multiplexer: host '{target_alias}' does not support remote magit"),
                    cx,
                );
                return;
            }
        }
        let dir = self
            .resolve_remote_context_dir(&target_alias, directory)
            .or_else(|| {
                self.multiplexer_clients
                    .connections
                    .get(&target_alias)?
                    .session
                    .as_ref()
                    .map(|s| s.cwd.clone())
                    .filter(|s| !s.is_empty())
            });
        let Some(handle) = self
            .multiplexer_clients
            .connections
            .get(&target_alias)
            .map(|c| c.handle.clone())
        else {
            return;
        };
        self.multiplexer_clients
            .pending_open_magit
            .insert(target_alias.clone());
        handle.send(ClientMsg::OpenMagit { directory: dir });
        self.echo(format!("multiplexer: opening magit on {target_alias}…"), cx);
    }

    /// Upload in-memory bytes (such as a pasted clipboard image) to a remote
    /// multiplexer host on a background thread and paste the staged host path
    /// into remote terminal `term_id`.
    pub(in crate::editor) fn multiplexer_client_upload_bytes_and_paste(
        &mut self,
        term_id: u64,
        filename: String,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return;
        };
        if rt.exited {
            self.echo("multiplexer: remote terminal has exited", cx);
            return;
        }
        if bytes.len() > MAX_UPLOAD_BYTES {
            self.echo(
                format!(
                    "multiplexer: clipboard image exceeds {} MiB upload limit",
                    MAX_UPLOAD_BYTES >> 20
                ),
                cx,
            );
            return;
        }
        let host_alias = rt.host_alias.clone();
        let Some((handle, _)) = self.validate_remote_upload_connection(
            &host_alias,
            false,
            &["uploads"],
            &format!("multiplexer: host '{host_alias}' does not support file uploads"),
            cx,
        ) else {
            return;
        };
        let tx = self.multiplexer_clients.ensure_drain(cx);
        self.echo(format!("Uploading {filename} to {host_alias}..."), cx);
        std::thread::spawn(move || {
            let (remote_paths, errors) = match handle.upload_file(&filename, &bytes) {
                Ok(resp) => (vec![resp.path], Vec::new()),
                Err(e) => (Vec::new(), vec![format!("'{filename}': {e}")]),
            };
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs: 0,
            });
        });
    }

    /// Upload locally dropped files to the remote multiplexer host on a
    /// background thread, then paste the staged host-side path(s) into the
    /// remote terminal `term_id`.
    pub(in crate::editor) fn multiplexer_client_upload_and_paste_files(
        &mut self,
        term_id: u64,
        files: Vec<PathBuf>,
        skipped_dirs: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = self.multiplexer_clients.remote_terminals.get(&term_id) else {
            return;
        };
        if rt.exited {
            self.echo("multiplexer: remote terminal has exited", cx);
            return;
        }
        let host_alias = rt.host_alias.clone();
        let Some((handle, _)) = self.validate_remote_upload_connection(
            &host_alias,
            false,
            &["uploads"],
            &format!("multiplexer: host '{host_alias}' does not support file uploads"),
            cx,
        ) else {
            return;
        };
        let tx = self.multiplexer_clients.ensure_drain(cx);
        self.echo(format_upload_status(&files, "files", &host_alias), cx);

        std::thread::spawn(move || {
            let mut remote_paths = Vec::new();
            let mut errors = Vec::new();
            for path in files {
                let (filename, bytes) = match read_upload_file(&path, "upload") {
                    Ok(pair) => pair,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };
                match handle.upload_file(&filename, &bytes) {
                    Ok(resp) => remote_paths.push(resp.path),
                    Err(e) => errors.push(format!("'{filename}': {e}")),
                }
            }
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::TermUploadComplete {
                term_id,
                host_alias,
                remote_paths,
                errors,
                skipped_dirs,
            });
        });
    }

    /// Upload locally dropped images for a remote multiplexed Writer (`prose-mode`)
    /// buffer on a background thread. Saved host buffers place the image beside the
    /// document (e.g. `assets/shot.png`); unsaved host buffers stage it under the
    /// host's uploads directory for automatic relocation on first save.
    pub(in crate::editor) fn multiplexer_client_upload_prose_images(
        &mut self,
        remote: RemoteDocHandle,
        files: Vec<PathBuf>,
        anchor: usize,
        cx: &mut Context<Self>,
    ) {
        let host_alias = remote.host_alias;
        let remote_buf_id = remote.remote_buf_id;
        let local_buf_id = self.active.id;
        let Some((handle, caps)) = self.validate_remote_upload_connection(
            &host_alias,
            remote.disconnected,
            &["prose_images", "uploads"],
            &format!("multiplexer: host '{host_alias}' does not support image uploads"),
            cx,
        ) else {
            return;
        };
        let supports_prose_images = caps.is_empty() || caps.iter().any(|c| c == "prose_images");

        let tx = self.multiplexer_clients.ensure_drain(cx);
        self.echo(format_upload_status(&files, "images", &host_alias), cx);

        std::thread::spawn(move || {
            let blob_dir = multiplexer_cache_dir().join("blobs");
            let mut uploaded = Vec::new();
            let mut errors = Vec::new();
            for path in files {
                let (filename, bytes) = match read_upload_file(&path, "image.png") {
                    Ok(pair) => pair,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };
                let res = if supports_prose_images {
                    handle.upload_buffer_image(remote_buf_id, &filename, &bytes)
                } else {
                    handle.upload_file(&filename, &bytes)
                };
                match res {
                    Ok(resp) => {
                        let markdown_src = resp.markdown_src.unwrap_or(resp.path);
                        // Pre-populate the client's local blob cache so the image
                        // renders immediately without waiting for a host blob fetch.
                        let cached_blob_path =
                            normalize_blob_sha256(&resp.sha256).and_then(|sha| {
                                let target = blob_dir.join(format!("{sha}.png"));
                                (target.exists()
                                    || write_bytes_atomic_private(&target, &bytes).is_ok())
                                .then_some(target)
                            });
                        uploaded.push(UploadedProseImage {
                            filename,
                            markdown_src,
                            cached_blob_path,
                            staged: resp.staged,
                        });
                    }
                    Err(e) => errors.push(format!("'{filename}': {e}")),
                }
            }
            let _ = tx.unbounded_send(MultiplexerClientUiEvent::ProseImageUploadComplete {
                local_buf_id,
                host_alias,
                anchor,
                uploaded,
                errors,
            });
        });
    }

    /// Forward terminal viewport resize to a remote terminal (debounced by size).
    pub(in crate::editor) fn multiplexer_client_send_term_resize(
        &mut self,
        term_id: u64,
        cols: usize,
        rows: usize,
    ) {
        let cols_u16 = cols.clamp(1, u16::MAX as usize) as u16;
        let rows_u16 = rows.clamp(1, u16::MAX as usize) as u16;
        let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&term_id) else {
            return;
        };
        if rt.last_sent_size == Some((cols_u16, rows_u16)) {
            return;
        }
        rt.last_sent_size = Some((cols_u16, rows_u16));
        let alias = rt.host_alias.clone();
        let buf_id = rt.remote_buf_id;
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TermResize {
                buf_id,
                cols: cols_u16,
                rows: rows_u16,
            });
        }
    }

    /// Send local cursor/mark presence to the remote host if the active buffer is remote.
    #[allow(dead_code)]
    pub(in crate::editor) fn multiplexer_client_send_presence(&self) {
        let Some(remote) = self.active.remote.as_deref() else {
            return;
        };
        if let Some(conn) = self.multiplexer_clients.connections.get(&remote.host_alias) {
            let mark = self
                .active
                .mark_active
                .then_some(self.active.selected_range.start);
            conn.handle.send(ClientMsg::Presence {
                buf_id: remote.remote_buf_id,
                cursor: CursorState {
                    point: self.point(),
                    mark,
                },
            });
        }
    }

    /// Clean up remote subscription & terminal state for a killed remote document.
    pub(in crate::editor) fn multiplexer_client_cleanup_remote(
        &mut self,
        doc_id: BufferId,
        remote: &RemoteDocHandle,
    ) {
        if let Some(conn) = self.multiplexer_clients.connections.get(&remote.host_alias) {
            conn.handle.send(ClientMsg::Unsubscribe {
                buf_id: remote.remote_buf_id,
            });
        }
        let term_id = REMOTE_TERM_ID_BIT | doc_id;
        self.multiplexer_clients.remote_terminals.remove(&term_id);
        self.publish_multiplexer_ui_snapshot();
    }

    /// Clean up remote subscription & terminal state when a remote buffer is killed locally.
    pub(in crate::editor) fn multiplexer_client_on_buffer_killed(&mut self, doc: &Document) {
        if let Some(remote) = doc.remote.as_deref() {
            let remote = remote.clone();
            self.multiplexer_client_cleanup_remote(doc.id, &remote);
        }
    }

    /// Submit a response to an active remote prompt (`PromptRequest`) if one is open.
    pub(crate) fn multiplexer_client_submit_prompt_response(
        &mut self,
        answer: Option<String>,
        _cx: &mut Context<Self>,
    ) {
        if let Some((alias, prompt_id)) = self.multiplexer_clients.active_remote_prompt.take()
            && let Some(conn) = self.multiplexer_clients.connections.get(&alias)
        {
            conn.handle
                .send(ClientMsg::PromptResponse { prompt_id, answer });
        }
    }

    /// If a remote transient menu is active, dispatch `command` to the host
    /// instead of evaluating it locally. Returns `true` when handled remotely.
    pub(in crate::editor) fn multiplexer_client_invoke_transient(
        &mut self,
        command: &str,
        sticky: bool,
    ) -> bool {
        let Some((alias, transient_id, remote_buf_id)) = (if sticky {
            self.multiplexer_clients.active_remote_transient.clone()
        } else {
            self.multiplexer_clients.active_remote_transient.take()
        }) else {
            return false;
        };
        let point = self
            .docs()
            .find(|d| {
                d.remote
                    .as_deref()
                    .is_some_and(|r| r.host_alias == alias && r.remote_buf_id == remote_buf_id)
            })
            .map(|d| d.selected_range.end)
            .unwrap_or(0);
        if let Some(conn) = self.multiplexer_clients.connections.get(&alias) {
            conn.handle.send(ClientMsg::TransientInvoke {
                transient_id,
                buf_id: remote_buf_id,
                command: command.to_string(),
                point,
            });
        }
        true
    }

    /// Dismiss any active remote transient menu, notifying the host.
    pub(in crate::editor) fn multiplexer_client_dismiss_transient(&mut self) {
        if let Some((alias, transient_id, _)) =
            self.multiplexer_clients.active_remote_transient.take()
            && let Some(conn) = self.multiplexer_clients.connections.get(&alias)
        {
            conn.handle
                .send(ClientMsg::TransientDismiss { transient_id });
        }
    }

    // ── Inbound event dispatcher (GPUI foreground) ──────────────────────────
}
