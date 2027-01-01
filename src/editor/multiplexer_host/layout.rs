//! Host inactive file/terminal/magit opening, scroll sync, and split/tab-group mutations.

use super::*;

impl Editor {
    /// Open a file into `self.inactive` on behalf of a remote client without
    /// stealing the host user's active buffer or pane focus.
    pub(super) fn multiplexer_open_file_inactive(
        &mut self,
        raw_path: &str,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let expanded = crate::util::expand_tilde(raw_path.trim());
        let path = PathBuf::from(&expanded);
        let joined = if path.is_absolute() {
            path
        } else {
            PathBuf::from(&self.process_cwd).join(path)
        };
        let raw_base = joined
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| joined.to_string_lossy().to_string());
        let abs = std::fs::canonicalize(&joined).unwrap_or(joined.clone());
        let base_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.to_string_lossy().to_string());
        if let Some(host) = &self.multiplexer_host {
            let exclude = host.sync.lock().unwrap().exclude_patterns.clone();
            if is_excluded_buffer(&base_name, Some(&abs.to_string_lossy()), &exclude)
                || is_excluded_buffer(&raw_base, Some(raw_path), &exclude)
                || is_excluded_buffer(&raw_base, Some(&joined.to_string_lossy()), &exclude)
            {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("path '{raw_path}' matches sensitive exclusion pattern"),
                    client_op_id: None,
                }];
            }
        }
        // Already open? Ensure it has a tab group when structured tab groups
        // are active, then re-announce its summary without switching focus.
        let existing = self
            .docs()
            .find(|d| d.path.as_deref() == Some(abs.as_path()))
            .map(|d| (d.id, d.name.clone()));
        if let Some((existing_id, existing_name)) = existing {
            if !self.is_single_pane_single_local_ws() {
                self.attach_inactive_buffer_to_new_local_tab_group(existing_name, false);
            }
            self.multiplexer_host_on_buffer_added(existing_id);
            cx.notify();
            return Vec::new();
        }
        const MAX_HOST_OPEN_BYTES: u64 = 64 << 20;
        let bytes = if abs.exists() {
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("stat {}: {e}", abs.display()),
                        client_op_id: None,
                    }];
                }
            };
            if !meta.is_file() {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("refusing to open non-regular file {}", abs.display()),
                    client_op_id: None,
                }];
            }
            if meta.len() > MAX_HOST_OPEN_BYTES {
                return vec![ServerMsg::Error {
                    code: ErrorCode::PayloadTooLarge,
                    message: format!(
                        "file {} exceeds {} MiB limit",
                        abs.display(),
                        MAX_HOST_OPEN_BYTES >> 20
                    ),
                    client_op_id: None,
                }];
            }
            match std::fs::read(&abs) {
                Ok(b) => b,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("read {}: {e}", abs.display()),
                        client_op_id: None,
                    }];
                }
            }
        } else {
            Vec::new()
        };
        let name = self.unique_buffer_name(&base_name, &abs);
        let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
        let mut doc = if is_binary {
            let mut d = make_document(name, Some(abs.clone()), "");
            d.hex = Some(Box::new(hexbuf::HexDoc::new(bytes)));
            d
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            make_document(name, Some(abs.clone()), &text)
        };
        doc.modified = false;
        let new_id = doc.id;
        let doc_name = doc.name.clone();
        self.inactive.push(doc);
        if !self.is_single_pane_single_local_ws() {
            self.attach_inactive_buffer_to_new_local_tab_group(doc_name, false);
        }
        self.reconcile_watches(cx);
        self.multiplexer_host_on_buffer_added(new_id);
        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Spawn a new local terminal buffer into `self.inactive` without changing
    /// host focus, broadcast `BufferAdded`, and return `(buf_id, buffer_name)`.
    fn multiplexer_create_inactive_terminal(
        &mut self,
        requested_name: Option<String>,
        program: Option<&str>,
        directory: Option<String>,
        tab_group_id: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<(BufferId, String), String> {
        let explicit_name = requested_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let explicit_unique = explicit_name.map(|mut term_name| {
            if self.doc_by_name(&term_name).is_some()
                || self.terminals.values().any(|t| t.buffer_name == term_name)
            {
                let base = term_name.trim_matches('*').to_string();
                let mut n = 2usize;
                loop {
                    let candidate = format!("*{base}-{n}*");
                    if self.doc_by_name(&candidate).is_none()
                        && !self.terminals.values().any(|t| t.buffer_name == candidate)
                    {
                        term_name = candidate;
                        break;
                    }
                    n += 1;
                }
            }
            term_name
        });

        let cwd = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(|d| {
                let expanded = PathBuf::from(crate::util::expand_tilde(&d));
                if expanded.is_absolute() {
                    expanded
                } else {
                    PathBuf::from(&self.process_cwd).join(expanded)
                }
            })
            .filter(|p| p.is_dir())
            .or_else(|| (!self.process_cwd.is_empty()).then(|| PathBuf::from(&self.process_cwd)));

        // Allocate a non-colliding host terminal id above Scheme's small ids and
        // well below `REMOTE_TERM_ID_BIT` (`1 << 62`).
        let mut id = (1u64 << 60) | (self.terminals.len() as u64 + 1);
        while self.terminals.contains_key(&id) {
            id += 1;
        }

        let mut launch = crate::terminal::TerminalLaunchConfig::from_settings(
            cx.global::<crate::settings::Settings>(),
        );
        launch.tab_group_id = tab_group_id;
        let env = crate::process::EnvOverrides::default();
        let program_spec = program.and_then(|s| {
            let mut parts = s.split_whitespace();
            let cmd = parts.next()?.to_string();
            let args: Vec<String> = parts.map(str::to_string).collect();
            Some((cmd, args))
        });
        let mut terminal = crate::terminal::Terminal::new(
            id,
            explicit_unique.clone().unwrap_or_default(),
            80,
            24,
            8,
            16,
            program_spec,
            cwd,
            &env,
            launch,
            self.term_events_tx.clone(),
        )
        .map_err(|e| format!("spawn terminal failed: {e}"))?;

        let term_name = match explicit_unique {
            Some(name) => name,
            None => {
                let desired = terminal.desired_name();
                let unique = self.unique_terminal_buffer_name(&desired, None);
                terminal.buffer_name = unique.clone();
                unique
            }
        };
        let is_dark = crate::glass::is_dark(cx.global::<crate::theme::Theme>().background());
        terminal.notify_color_scheme(is_dark);
        self.last_terminal_is_dark = Some(is_dark);
        self.terminals.insert(id, terminal);
        let doc = make_special_document(term_name.clone(), "term", "");
        let new_id = doc.id;
        self.inactive.push(doc);
        self.multiplexer_host_on_buffer_added(new_id);
        cx.notify();
        Ok((new_id, term_name))
    }

    /// Spawn a new local terminal buffer on the host without switching the host
    /// user's active buffer or pane focus, then broadcast `BufferAdded`.
    pub(super) fn multiplexer_spawn_terminal_inactive(
        &mut self,
        requested_name: Option<String>,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        match self.multiplexer_create_inactive_terminal(requested_name, None, directory, None, cx) {
            Ok((_, term_name)) => {
                if !self.is_single_pane_single_local_ws() {
                    self.attach_inactive_buffer_to_new_local_tab_group(term_name, false);
                }
                self.sync_buffers();
                cx.notify();
                Vec::new()
            }
            Err(message) => vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message,
                client_op_id: None,
            }],
        }
    }

    /// Handle `ClientMsg::BufferScroll`: apply the client's vertical (and
    /// optional horizontal) scroll position to the host document and any panes
    /// displaying it.
    pub(super) fn multiplexer_handle_buffer_scroll(
        &mut self,
        buf_id: BufferId,
        tab_group_id: Option<u64>,
        pane_id: Option<usize>,
        top_line: f32,
        h_scroll: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        if !self
            .multiplexer_host
            .as_ref()
            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc))
        {
            return;
        }
        let top_line = if top_line.is_finite() {
            top_line.max(0.0)
        } else {
            0.0
        };
        let doc_name = doc.name.clone();
        let is_hex = doc.hex.is_some();
        let is_grid = doc.grid.is_some();

        if is_hex {
            if let Some(d) = self.doc_by_id_mut(buf_id)
                && let Some(h) = d.hex.as_deref_mut()
            {
                let len = h.data.len();
                h.view.top = top_line.round() as usize;
                h.view.clamp_top(len);
            }
            cx.notify();
            return;
        }

        if is_grid {
            if let Some(d) = self.doc_by_id_mut(buf_id)
                && let Some(g) = d.grid.as_deref_mut()
            {
                g.view.scroll_y = f64::from(top_line);
                if let Some(hx) = h_scroll.filter(|v| v.is_finite()) {
                    g.view.scroll_x = f64::from(hx.max(0.0));
                }
                g.view.clamp_scroll();
            }
            cx.notify();
            return;
        }

        // Text / Special buffer: convert fractional lines into host pixels.
        let lh = f32::from(self.line_height).max(1.0);
        let desired_px = (top_line * lh).max(0.0);
        let applied_px = if self.active.id == buf_id {
            let vh = f32::from(self.viewport_height);
            let max = self.max_scroll_offset(vh);
            let clamped = if max > 0.0 || vh > 0.0 {
                desired_px.clamp(0.0, max)
            } else {
                desired_px
            };
            self.active.scroll_offset = px(clamped);
            if let Some(hx) = h_scroll.filter(|v| v.is_finite())
                && !self.word_wrap
            {
                self.h_scroll_offset = px(hx.max(0.0));
            }
            clamped
        } else {
            if let Some(d) = self.doc_by_id_mut(buf_id) {
                let line_count = d.buffer.line_count().max(1);
                let max_est = (line_count.saturating_sub(1) as f32 * lh).max(0.0);
                let clamped = desired_px.min(max_est);
                d.scroll_offset = px(clamped);
                clamped
            } else {
                desired_px
            }
        };

        // Keep matching pane scroll state in sync (both active and background tab groups).
        let active_ws_id = self.active_tab_group_id();
        let active_matches_group = tab_group_id.is_none_or(|gid| active_ws_id == Some(gid));
        let mut updated_specific = false;
        if active_matches_group
            && let Some(pid) = pane_id
            && let Some(p) = self
                .panes
                .iter_mut()
                .find(|p| p.id == pid && p.buffer == doc_name)
        {
            p.scroll = px(applied_px);
            updated_specific = true;
        }
        if !updated_specific {
            for p in &mut self.panes {
                if p.buffer == doc_name {
                    p.scroll = px(applied_px);
                }
            }
        }
        for (ws_idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if ws_idx == self.active_workspace_idx || ws.host.is_remote() {
                continue;
            }
            if tab_group_id.is_some_and(|gid| ws.id != gid) {
                continue;
            }
            for p in &mut ws.panes {
                if p.buffer == doc_name && pane_id.is_none_or(|pid| p.id == pid) {
                    p.scroll = px(applied_px);
                }
            }
        }
        cx.notify();
    }

    /// Resolve a local host workspace tab group id from an explicit
    /// `tab_group_id`, a `buf_id` currently displayed in a pane, or the active
    /// local workspace tab.
    pub(super) fn multiplexer_resolve_host_tab_group(
        &self,
        tab_group_id: Option<u64>,
        buf_id: Option<BufferId>,
    ) -> Option<u64> {
        if let Some(gid) = tab_group_id
            && self
                .workspace_tabs
                .iter()
                .any(|w| w.id == gid && w.host.is_local())
        {
            return Some(gid);
        }
        if let Some(bid) = buf_id
            && let Some(doc_name) = self.doc_by_id(bid).map(|d| d.name.as_str())
        {
            if self.active_workspace_host().is_local()
                && self.panes.iter().any(|p| p.buffer == doc_name)
            {
                return self.active_tab_group_id();
            }
            for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
                if ws.host.is_remote() || ws_idx == self.active_workspace_idx {
                    continue;
                }
                if ws.panes.iter().any(|p| p.buffer == doc_name) {
                    return Some(ws.id);
                }
            }
        }
        self.preferred_local_workspace_id()
    }

    /// Run `f` while suppressing intermediate host broadcasts (such as
    /// mid-mutation `TabGroupsUpdated` frames) so multi-step tab-group changes
    /// emit a single atomic snapshot when finished.
    pub(super) fn with_suppressed_host_broadcast<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let prev = if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            let prev = sync.suppress_host_broadcast;
            sync.suppress_host_broadcast = true;
            Some(prev)
        } else {
            None
        };
        let out = f(self);
        if let Some(prev) = prev
            && let Some(host) = &self.multiplexer_host
        {
            host.sync.lock().unwrap().suppress_host_broadcast = prev;
        }
        out
    }

    /// Synchronously evaluate a Scheme action inside the currently active
    /// workspace tab group (used inside `with_target_tab_group` so background
    /// tab-group commands apply to that tab group instead of running async
    /// later in the host user's active tab group).
    fn run_scheme_action_sync(&mut self, name: &str, arg: Option<&str>, cx: &mut Context<Self>) {
        self.publish_point();
        let (cmds, _) = match arg {
            Some(a) => self
                .script
                .eval_collecting_within(&format!("({name} {a:?})"), Duration::from_secs(3)),
            None => self.script.call_action_within(name, Duration::from_secs(3)),
        };
        for cmd in cmds {
            self.apply_command(cmd, cx);
        }
    }

    /// Handle `ClientMsg::SplitPane`: split the requested pane inside the
    /// target host workspace tab group (without stealing host focus if it is a
    /// background tab group) and broadcast updated tab groups to all clients.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn multiplexer_handle_split_pane(
        &mut self,
        perms: &PeerPermissions,
        tab_group_id: Option<u64>,
        pane_id: Option<usize>,
        buf_id: Option<BufferId>,
        vertical: bool,
        ratio: Option<f32>,
        action: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let res = self.with_suppressed_host_broadcast(|ed| {
            // Preserve all visible tabs when leaving single-workspace single-pane
            // mode, and ensure an unattached Primary buffer gets its own tab group
            // before resolving `target_ws_id` so splitting it does not hijack the
            // host user's active tab.
            ed.promote_single_workspace_primary_buffers_to_tab_groups(None);
            let Some(target_ws_id) = ed.multiplexer_resolve_host_tab_group(tab_group_id, buf_id)
            else {
                return Err("no host tab group available to split".to_string());
            };
            let axis = SplitAxis::from_vertical(vertical);
            let split_ratio = ratio.unwrap_or(0.5);
            let buf_name_hint = buf_id.and_then(|bid| ed.doc_by_id(bid).map(|d| d.name.clone()));
            let can_eval = perms.can_eval_commands;

            ed.with_target_tab_group(Some(target_ws_id), cx, |ed, cx| {
                let src_pane = pane_id
                    .filter(|&pid| ed.layout.contains(pid) && ed.pane(pid).is_some())
                    .or_else(|| {
                        buf_name_hint.as_deref().and_then(|name| {
                            ed.panes
                                .iter()
                                .find(|p| p.buffer == name && ed.layout.contains(p.id))
                                .map(|p| p.id)
                        })
                    })
                    .unwrap_or(ed.selected_pane);

                ed.select_pane(src_pane, cx);

                let eff_action = match action.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("default") => s.to_string(),
                    _ => {
                        let major = if ed.pane_terminal_id(src_pane).is_some() {
                            Some("term".to_string())
                        } else {
                            ed.pane_major_mode(src_pane).map(str::to_string)
                        };
                        cx.global::<crate::settings::Settings>()
                            .split_action_for(major.as_deref())
                            .to_string()
                    }
                };

                match eff_action.trim() {
                    "same" | "clone" => {
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                    }
                    "new" | "empty" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_empty_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "grid" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_grid_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "prose" | "writer" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.new_prose_buffer(cx);
                        ed.multiplexer_host_on_buffer_added(ed.active.id);
                    }
                    "scratch" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.open_scratch_buffer(cx);
                    }
                    "welcome" => {
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        if ed.has_buffer("*welcome*") {
                            ed.switch_to_buffer_in_current_pane("*welcome*", true, cx);
                        } else {
                            ed.switch_to_doc(make_special_document(
                                "*welcome*".into(),
                                "welcome-mode",
                                "",
                            ));
                            ed.after_activation(true, cx);
                        }
                        ed.run_scheme_action_sync("welcome", None, cx);
                    }
                    "" | "term" | "terminal" | "new-terminal" => {
                        let start_dir = ed
                            .active_tab_group_terminal_directory()
                            .map(|p| p.to_string_lossy().into_owned());
                        let tab_group_id = ed.active_tab_group_id();
                        let (_, term_name) = ed.multiplexer_create_inactive_terminal(
                            None,
                            None,
                            start_dir,
                            tab_group_id,
                            cx,
                        )?;
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.switch_to_buffer_in_current_pane(&term_name, true, cx);
                    }
                    cmd if cmd.starts_with("program:") => {
                        let prog = cmd.trim_start_matches("program:").trim();
                        if prog.is_empty() {
                            return Err("program split action requires an argument".into());
                        }
                        let start_dir = ed
                            .active_tab_group_terminal_directory()
                            .map(|p| p.to_string_lossy().into_owned());
                        let tab_group_id = ed.active_tab_group_id();
                        let (_, term_name) = ed.multiplexer_create_inactive_terminal(
                            None,
                            Some(prog),
                            start_dir,
                            tab_group_id,
                            cx,
                        )?;
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.select_pane(new_id, cx);
                        ed.switch_to_buffer_in_current_pane(&term_name, true, cx);
                    }
                    cmd => {
                        if !can_eval {
                            return Err("command split action requires owner permissions".into());
                        }
                        let (name, arg) = match cmd.split_once('\0') {
                            Some((n, a)) => (n, Some(a)),
                            None => (cmd, None),
                        };
                        let new_id = ed.next_pane_id;
                        ed.split_window_ratio_local(axis, split_ratio, cx);
                        ed.mark_pane_ephemeral(new_id);
                        ed.select_pane(new_id, cx);
                        ed.run_scheme_action_sync(name, arg, cx);
                    }
                }
                Ok(())
            })
        });

        self.sync_tab_groups();
        cx.notify();
        match res {
            Ok(()) => Vec::new(),
            Err(message) => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message,
                client_op_id: None,
            }],
        }
    }

    /// Handle `ClientMsg::ClosePane`: remove a non-sole split pane from the
    /// target host workspace tab group and broadcast updated tab groups.
    pub(super) fn multiplexer_handle_close_pane(
        &mut self,
        tab_group_id: Option<u64>,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(target_ws_id) = self.multiplexer_resolve_host_tab_group(tab_group_id, None) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "no host tab group available".into(),
                client_op_id: None,
            }];
        };
        let _ = self.with_target_tab_group(Some(target_ws_id), cx, |ed, cx| {
            ed.close_pane_if_not_sole(pane_id, cx);
            Ok(())
        });
        self.sync_tab_groups();
        cx.notify();
        Vec::new()
    }

    /// Handle `ClientMsg::NewTabGroup`: create a new local workspace tab group
    /// on the host (without stealing the host user's active tab group) and
    /// broadcast `BufferAdded` + `TabGroupsUpdated`.
    pub(super) fn multiplexer_handle_new_tab_group(
        &mut self,
        perms: &PeerPermissions,
        action: Option<String>,
        arg: Option<String>,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let choice = match action.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("default") => {
                s.to_ascii_lowercase()
            }
            _ => {
                let raw = cx
                    .global::<crate::settings::Settings>()
                    .startup_buffer()
                    .trim()
                    .to_ascii_lowercase();
                if raw == "welcome" {
                    "empty".to_string()
                } else {
                    raw
                }
            }
        };

        let home_or_dir = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .or_else(|| crate::runtime::home_dir().map(|p| p.to_string_lossy().into_owned()));

        let created: Result<(Option<BufferId>, String), (ErrorCode, String)> = self
            .with_suppressed_host_broadcast(|ed| {
                let res: Result<(Option<BufferId>, String), (ErrorCode, String)> = match choice
                    .as_str()
                {
                    "terminal" | "term" => ed
                        .multiplexer_create_inactive_terminal(None, None, home_or_dir, None, cx)
                        .map(|(id, name)| (Some(id), name))
                        .map_err(|e| (ErrorCode::Internal, e)),
                    "program" => {
                        let Some(prog) = arg.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        else {
                            return Err((
                                ErrorCode::InvalidRequest,
                                "program action requires an argument".into(),
                            ));
                        };
                        ed.multiplexer_create_inactive_terminal(
                            None,
                            Some(prog),
                            home_or_dir,
                            None,
                            cx,
                        )
                        .map(|(id, name)| (Some(id), name))
                        .map_err(|e| (ErrorCode::Internal, e))
                    }
                    "grid" => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "[Spreadsheet]".to_string()
                            } else {
                                format!("[Spreadsheet]<{n}>")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let wb = sheets::grid::model::Workbook::from_cells("Sheet1", Vec::new());
                        let grid_doc =
                            grid::GridDoc::new(wb, Some("csv".into()), 0, &ed.grid_ui.opts);
                        let mut doc = make_document(name.clone(), None, "");
                        doc.grid = Some(Box::new(grid_doc));
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        ed.multiplexer_host_on_buffer_added(new_id);
                        Ok((Some(new_id), name))
                    }
                    "prose" | "writer" => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "untitled.md".to_string()
                            } else {
                                format!("untitled<{n}>.md")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let mut doc = make_document(name.clone(), None, "");
                        let mut pdoc = prosebuf::ProseDoc::new(
                            "markdown".to_string(),
                            Some("markdown".to_string()),
                            crate::prose::ProseView::default(),
                        );
                        pdoc.sync("");
                        doc.prose = Some(Box::new(pdoc));
                        doc.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new(
                            "prose-mode",
                        ));
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        ed.multiplexer_host_on_buffer_added(new_id);
                        Ok((Some(new_id), name))
                    }
                    "scratch" => {
                        let new_id = if !ed.has_buffer("*scratch*") {
                            let doc = make_document("*scratch*".into(), None, "");
                            let id = doc.id;
                            ed.inactive.push(doc);
                            ed.multiplexer_host_on_buffer_added(id);
                            Some(id)
                        } else {
                            ed.doc_by_name("*scratch*").map(|d| d.id)
                        };
                        Ok((new_id, "*scratch*".to_string()))
                    }
                    "welcome" => {
                        let new_id = if !ed.has_buffer("*welcome*") {
                            let doc = make_special_document("*welcome*".into(), "welcome-mode", "");
                            let id = doc.id;
                            ed.inactive.push(doc);
                            ed.multiplexer_host_on_buffer_added(id);
                            Some(id)
                        } else {
                            ed.doc_by_name("*welcome*").map(|d| d.id)
                        };
                        Ok((new_id, "*welcome*".to_string()))
                    }
                    "command" if !perms.can_eval_commands => Err((
                        ErrorCode::Forbidden,
                        "command new-tab action requires owner permissions".into(),
                    )),
                    // "empty", "new", authorized "command", or any unrecognized default value.
                    _ => {
                        let mut n = 1usize;
                        let name = loop {
                            let candidate = if n == 1 {
                                "[No Name]".to_string()
                            } else {
                                format!("[No Name]<{n}>")
                            };
                            if !ed.has_buffer(&candidate) {
                                break candidate;
                            }
                            n += 1;
                        };
                        let doc = make_document(name.clone(), None, "");
                        let new_id = doc.id;
                        ed.inactive.push(doc);
                        if choice != "command" {
                            ed.multiplexer_host_on_buffer_added(new_id);
                        }
                        Ok((Some(new_id), name))
                    }
                };
                let (new_id, buf_name) = res?;

                // Preserve every previously visible tab when transitioning from
                // single-workspace single-pane mode into multi-tab-group mode.
                ed.promote_single_workspace_primary_buffers_to_tab_groups(new_id);

                let ws_id = ed.next_workspace_id;
                ed.next_workspace_id += 1;
                let mut pane0 = Pane::new(0, buf_name.clone(), 0, px(0.));
                if choice == "command" {
                    pane0.ephemeral_initial = true;
                }
                ed.workspace_tabs.push(WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![pane0],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: choice == "scratch",
                });

                if choice == "command"
                    && let Some(cmd_name) = arg.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    let seed_name = buf_name.clone();
                    let _ = ed.with_target_tab_group(Some(ws_id), cx, |ed, cx| {
                        ed.run_scheme_action_sync(cmd_name, None, cx);
                        // If the command replaced the ephemeral seed buffer,
                        // drop the unused `[No Name]` seed instead of leaking it.
                        if ed.active.name != seed_name
                            && !ed.panes.iter().any(|p| p.buffer == seed_name)
                            && let Some(idx) = ed.inactive_index(&seed_name)
                        {
                            ed.inactive.remove(idx);
                        }
                        Ok(())
                    });
                } else if choice == "welcome" {
                    let _ = ed.with_target_tab_group(Some(ws_id), cx, |ed, cx| {
                        ed.run_scheme_action_sync("welcome", None, cx);
                        Ok(())
                    });
                }

                Ok((new_id, buf_name))
            });

        if let Err((code, message)) = created {
            return vec![ServerMsg::Error {
                code,
                message,
                client_op_id: None,
            }];
        }

        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Handle `ClientMsg::CloseTabGroup`: remove local workspace tab group
    /// `tab_group_id` on the host and kill buffers exclusive to it (without
    /// stealing host focus when closing a background tab group).
    pub(super) fn multiplexer_handle_close_tab_group(
        &mut self,
        tab_group_id: u64,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.id == tab_group_id && w.host.is_local())
        else {
            return Vec::new();
        };

        self.with_suppressed_host_broadcast(|ed| {
            let local_indices: Vec<usize> = ed
                .workspace_tabs
                .iter()
                .enumerate()
                .filter(|(_, w)| w.host.is_local())
                .map(|(i, _)| i)
                .collect();

            let closing_buffers: Vec<String> = {
                let panes = if idx == ed.active_workspace_idx {
                    &ed.panes
                } else {
                    &ed.workspace_tabs[idx].panes
                };
                let mut names = Vec::new();
                for p in panes {
                    if !names.contains(&p.buffer) {
                        names.push(p.buffer.clone());
                    }
                }
                names
            };
            let other_buffers: HashSet<String> = ed
                .workspace_tabs
                .iter()
                .enumerate()
                .filter(|(i, w)| *i != idx && w.host.is_local())
                .flat_map(|(i, ws)| {
                    let panes = if i == ed.active_workspace_idx {
                        &ed.panes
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

            if local_indices.len() <= 1 {
                for name in exclusive {
                    if !matches!(name.as_str(), "*scratch*" | "*Messages*") && ed.has_buffer(&name)
                    {
                        if name == ed.active.name {
                            ed.kill_active_buffer(cx);
                        } else {
                            ed.kill_buffer_named(&name, cx);
                        }
                    }
                }
                return;
            }

            if idx == ed.active_workspace_idx {
                let pos = local_indices.iter().position(|&i| i == idx).unwrap_or(0);
                let neighbor = if pos > 0 {
                    local_indices[pos - 1]
                } else {
                    local_indices[1]
                };
                ed.swap_workspace_tab_state(neighbor);
                ed.sync_active_buffer_to_selected_pane(cx);
            }
            ed.workspace_tabs.remove(idx);
            if idx < ed.active_workspace_idx {
                ed.active_workspace_idx -= 1;
            }
            for name in exclusive {
                if !matches!(name.as_str(), "*scratch*" | "*Messages*") && ed.has_buffer(&name) {
                    ed.kill_buffer_named(&name, cx);
                }
            }
        });

        self.sync_buffers();
        cx.notify();
        Vec::new()
    }

    /// Open (or refresh) `*magit*` on the host for the git repository enclosing
    /// `directory` without stealing host focus, and send `BufferAdded` directly
    /// to the requesting client so it switches straight to `host:*magit*`.
    pub(super) fn multiplexer_open_magit_inactive(
        &mut self,
        client_id: ClientId,
        directory: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let target_dir = directory
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(|d| {
                let expanded = PathBuf::from(crate::util::expand_tilde(&d));
                if expanded.is_absolute() {
                    expanded
                } else {
                    PathBuf::from(&self.process_cwd).join(expanded)
                }
            })
            .unwrap_or_else(|| PathBuf::from(&self.process_cwd));

        let repo_root = ::gix::discover(&target_dir)
            .ok()
            .and_then(|repo| repo.workdir().map(|p| p.to_string_lossy().into_owned()));
        let Some(repo_root) = repo_root else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "Not inside a git repository".into(),
                client_op_id: None,
            }];
        };

        let expr = format!("(magit-status-in {repo_root:?})");
        let mut replies = self.multiplexer_eval_and_intercept(client_id, 0, None, &expr, None, cx);
        if let Some(magit_id) = self.doc_by_name("*magit*").map(|d| d.id) {
            if !self.is_single_pane_single_local_ws() {
                self.attach_inactive_buffer_to_new_local_tab_group("*magit*".to_string(), false);
                self.sync_tab_groups();
                cx.notify();
            }
            if let Some(summary) = self.multiplexer_summary_for_id(magit_id) {
                replies.push(ServerMsg::BufferAdded { summary });
            }
        }
        replies
    }

    // ── Save any buffer by BufferId without stealing host focus ─────────────
}
