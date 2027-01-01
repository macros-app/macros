//! Host Scheme eval interception, special buffer actions, remote transients, and prompts.

use super::*;

impl Editor {
    /// Evaluate `expr` on behalf of remote `client_id` against `buf_id` (if
    /// present and allowed) without hijacking the host user's active buffer,
    /// minibuffer, Helm picker, or transient popup. Any UI surface opened by
    /// `expr` is intercepted and returned as `ServerMsg`s for the requesting
    /// client.
    pub(super) fn multiplexer_eval_and_intercept(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        self.multiplexer_eval_and_intercept_ex(
            client_id,
            buf_id,
            point_override,
            expr,
            invoked_transient,
            None,
            false,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn multiplexer_eval_and_intercept_ex(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        if allow_layout_changes {
            let target_ws_id = self
                .multiplexer_resolve_host_tab_group(tab_group_id, (buf_id != 0).then_some(buf_id));
            let res = self.with_target_tab_group(target_ws_id, cx, |ed, cx| {
                Ok(ed.multiplexer_eval_and_intercept_inner(
                    client_id,
                    buf_id,
                    point_override,
                    expr,
                    invoked_transient,
                    target_ws_id,
                    true,
                    cx,
                ))
            });
            self.sync_tab_groups();
            return res.unwrap_or_default();
        }
        self.multiplexer_eval_and_intercept_inner(
            client_id,
            buf_id,
            point_override,
            expr,
            invoked_transient,
            tab_group_id,
            false,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn multiplexer_eval_and_intercept_inner(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        point_override: Option<usize>,
        expr: &str,
        invoked_transient: Option<(u64, bool)>,
        tab_group_id: Option<u64>,
        allow_layout_changes: bool,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let target_name = if buf_id != 0 {
            self.doc_by_id(buf_id).and_then(|doc| {
                let allowed = self
                    .multiplexer_host
                    .as_ref()
                    .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
                allowed.then(|| doc.name.clone())
            })
        } else {
            None
        };

        // Snapshot host-local UI panels before running remote Scheme so any
        // panel opened during `expr` is unambiguously remote-originated and
        // never disrupts the host user's own minibuffer, Helm, or transient.
        let saved_mb = self.minibuffer.take();
        let saved_completing = std::mem::take(&mut self.completing_candidates);
        let saved_helm = self.helm.take();
        let saved_transient = self.transient.take();
        let prev_echo_count = self.echo_count;

        if let Some(point) = point_override
            && target_name.is_some()
            && let Some(doc) = self.doc_by_id_mut(buf_id)
        {
            let clamped_pt = point.min(doc.buffer.len());
            doc.selected_range = clamped_pt..clamped_pt;
        }
        let orig_active_id = self.active.id;
        let orig_selected_pane = self.selected_pane;
        let orig_leaf_count = self.layout.leaves().len();
        let target_is_active = self.active.id == buf_id;
        let saved_pane = self
            .panes
            .iter()
            .find(|p| p.id == self.selected_pane)
            .cloned();
        let mut restore_host_focus = !allow_layout_changes;
        let mut restore_selected_pane: Option<usize> = None;
        let saved_active = if allow_layout_changes {
            if !target_is_active && let Some(name) = &target_name {
                if let Some(pid) = self.pane_showing_buffer(name) {
                    restore_selected_pane = Some(orig_selected_pane);
                    self.select_pane(pid, cx);
                    None
                } else if let Some(idx) = self.inactive_index(name) {
                    // Target buffer is not displayed in any pane of this tab
                    // group: temporarily activate it without overwriting the
                    // host user's pane buffer.
                    restore_host_focus = true;
                    let target_doc = self.inactive.remove(idx);
                    Some(std::mem::replace(&mut self.active, target_doc))
                } else {
                    None
                }
            } else {
                None
            }
        } else if !target_is_active
            && let Some(name) = &target_name
            && let Some(idx) = self.inactive_index(name)
        {
            let target_doc = self.inactive.remove(idx);
            Some(std::mem::replace(&mut self.active, target_doc))
        } else {
            None
        };

        self.publish_point();
        let (cmds, eval_err) = self
            .script
            .eval_collecting_within(expr, Duration::from_secs(3));
        let mut saw_transient_quit = false;
        for cmd in cmds {
            if matches!(cmd, crate::script::EditorCommand::TransientQuit) {
                saw_transient_quit = true;
            }
            // Pane splits and window focus stay isolated for SpecialAction /
            // OpenMagit, while explicit `EvalCommand` invocations (like
            // `compile`) are allowed to split/display inside their tab group.
            let cmd = if allow_layout_changes {
                cmd
            } else {
                match cmd {
                    crate::script::EditorCommand::SplitWindowBelow
                    | crate::script::EditorCommand::SplitWindowRight
                    | crate::script::EditorCommand::SplitWindowRightRatio(_)
                    | crate::script::EditorCommand::OtherWindow
                    | crate::script::EditorCommand::SelectWindow(_)
                    | crate::script::EditorCommand::DeleteWindow
                    | crate::script::EditorCommand::DeleteOtherWindows => continue,
                    crate::script::EditorCommand::KillBufferAndWindow => {
                        crate::script::EditorCommand::KillBuffer
                    }
                    other => other,
                }
            };
            self.apply_command(cmd, cx);
        }

        // Intercept any transient, minibuffer, or Helm picker opened by the
        // remote command before restoring host-local UI state.
        let mut replies = Vec::new();
        let opened_transient = self.transient.take();
        let opened_mb = self.minibuffer.take();
        let opened_completing = std::mem::take(&mut self.completing_candidates);
        let opened_helm = self.helm.take();

        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();

            if let Some(tr) = opened_transient {
                if let Some((old_id, _)) = invoked_transient {
                    sync.pending_transients.remove(&old_id);
                }
                let transient_id = sync.next_transient_id;
                sync.next_transient_id += 1;
                let mut allowed_commands = HashSet::new();
                let columns: Vec<WireTransientColumn> = tr
                    .columns
                    .into_iter()
                    .map(|col| WireTransientColumn {
                        title: col.title,
                        rows: col
                            .rows
                            .into_iter()
                            .map(|r| {
                                allowed_commands.insert(r.command.clone());
                                let pretty = pretty_key(&r.key);
                                let key_display = (pretty != r.key).then_some(pretty);
                                let switch_state = parse_transient_switch(&r.label);
                                WireTransientRow {
                                    key: r.key,
                                    key_display,
                                    label: r.label,
                                    command: r.command,
                                    switch_state,
                                }
                            })
                            .collect(),
                    })
                    .collect();
                sync.pending_transients.insert(
                    transient_id,
                    PendingRemoteTransient {
                        client_id,
                        buf_id,
                        sticky: tr.sticky,
                        allowed_commands,
                    },
                );
                replies.push(ServerMsg::TransientOpen {
                    transient_id,
                    buf_id,
                    title: tr.title,
                    sticky: tr.sticky,
                    columns,
                });
            } else if let Some((old_id, was_sticky)) = invoked_transient
                && (!was_sticky || saw_transient_quit)
            {
                sync.pending_transients.remove(&old_id);
                replies.push(ServerMsg::TransientClose {
                    transient_id: old_id,
                });
            }

            if let Some(mb) = opened_mb {
                let prompt_id = sync.next_prompt_id;
                sync.next_prompt_id += 1;
                let (kind, callback, candidates) = match &mb.purpose {
                    MinibufferPurpose::SchemeCompleting(cb) => {
                        let k = if opened_completing.is_empty() {
                            PromptKind::Minibuffer
                        } else {
                            PromptKind::Choice
                        };
                        (k, cb.clone(), opened_completing)
                    }
                    MinibufferPurpose::SchemeCallback(cb)
                    | MinibufferPurpose::SchemeCompletingDynamic(cb)
                    | MinibufferPurpose::SchemeReadFile(cb) => {
                        (PromptKind::Minibuffer, cb.clone(), Vec::new())
                    }
                    MinibufferPurpose::SchemeYesNo(cb) => {
                        (PromptKind::Confirm, cb.clone(), Vec::new())
                    }
                    _ => (PromptKind::Minibuffer, String::new(), Vec::new()),
                };
                if !callback.is_empty() {
                    sync.pending_prompts.insert(
                        prompt_id,
                        PendingRemotePrompt::Minibuffer {
                            client_id,
                            buf_id,
                            tab_group_id,
                            allow_layout_changes,
                            kind,
                            callback,
                        },
                    );
                }
                replies.push(ServerMsg::PromptRequest {
                    prompt_id,
                    buf_id,
                    kind,
                    prompt: mb.prompt.to_string(),
                    initial: (!mb.input.is_empty()).then(|| mb.input.clone()),
                    candidates,
                });
            }

            if let Some(helm) = opened_helm
                && let Some(choice) = helm.into_remote_choice()
            {
                let prompt_id = sync.next_prompt_id;
                sync.next_prompt_id += 1;
                let kind = if choice.candidates.is_empty() {
                    PromptKind::Minibuffer
                } else {
                    PromptKind::Choice
                };
                sync.pending_prompts.insert(
                    prompt_id,
                    PendingRemotePrompt::HelmChoice {
                        client_id,
                        buf_id,
                        tab_group_id,
                        allow_layout_changes,
                        candidate_callbacks: choice.candidate_callbacks,
                        default_callback: choice.default_callback,
                        execute_command: choice.execute_command,
                    },
                );
                replies.push(ServerMsg::PromptRequest {
                    prompt_id,
                    buf_id,
                    kind,
                    prompt: choice.prompt,
                    initial: None,
                    candidates: choice.candidates,
                });
            }
        }

        if allow_layout_changes && replies.is_empty() {
            if let Some(err) = eval_err {
                replies.push(ServerMsg::Echo {
                    message: format!("remote eval error: {err}"),
                });
            } else if self.echo_count != prev_echo_count && !self.status.is_empty() {
                replies.push(ServerMsg::Echo {
                    message: self.status.to_string(),
                });
            }
        }

        // Restore host-local UI panels and active buffer/pane focus (unless
        // `allow_layout_changes` requested keeping the command's layout effect).
        self.minibuffer = saved_mb;
        self.completing_candidates = saved_completing;
        self.helm = saved_helm;
        self.transient = saved_transient;

        if restore_host_focus {
            if let Some(orig_active) = saved_active {
                let orig_id = orig_active.id;
                if self.active.id != orig_id {
                    let mutated_target = std::mem::replace(&mut self.active, orig_active);
                    if !self.inactive.iter().any(|d| d.id == mutated_target.id) {
                        self.inactive.push(mutated_target);
                    }
                }
                if let Some(prev_pane) = saved_pane
                    && let Some(pane) = self.panes.iter_mut().find(|p| p.id == orig_selected_pane)
                {
                    *pane = prev_pane;
                }
                self.publish_point();
            } else if self.active.id != orig_active_id {
                // Even when the remote command ran against the host's active buffer
                // (or `buf_id == 0`), restore the host user's original active buffer
                // and pane if Scheme switched buffers (e.g. `(magit-status-in ...)`).
                if let Some(idx) = self.inactive.iter().position(|d| d.id == orig_active_id) {
                    let orig_active = self.inactive.remove(idx);
                    let opened = std::mem::replace(&mut self.active, orig_active);
                    if !self.inactive.iter().any(|d| d.id == opened.id) {
                        self.inactive.push(opened);
                    }
                }
                if let Some(prev_pane) = saved_pane
                    && let Some(pane) = self.panes.iter_mut().find(|p| p.id == orig_selected_pane)
                {
                    *pane = prev_pane;
                }
                self.publish_point();
            }
        } else if let Some(orig_pid) = restore_selected_pane
            && self.layout.leaves().len() == orig_leaf_count
            && self.selected_pane != orig_pid
            && self.pane(orig_pid).is_some()
            && self.layout.contains(orig_pid)
        {
            self.select_pane(orig_pid, cx);
        }
        cx.notify();
        replies
    }

    pub(super) fn multiplexer_apply_special_action(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        buf_id: BufferId,
        action: SpecialInput,
        point: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let mode_name = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            doc.special.clone()
        };

        let wrap_expr = |raw: &str| {
            let t = raw.trim();
            if t.starts_with('(') {
                t.to_string()
            } else {
                format!("({t})")
            }
        };
        let expr = match action {
            SpecialInput::Command { name } => {
                if !perms.can_eval_commands {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "command evaluation requires owner permissions".into(),
                        client_op_id: None,
                    }];
                }
                wrap_expr(&name)
            }
            SpecialInput::Key { chord } => {
                let Some(cmd) = mode_name
                    .as_deref()
                    .and_then(|m| self.keymap.resolve_mode(m, &chord))
                    .map(str::to_string)
                else {
                    return Vec::new();
                };
                wrap_expr(&cmd)
            }
        };

        self.multiplexer_eval_and_intercept(client_id, buf_id, Some(point), &expr, None, cx)
    }

    pub(super) fn multiplexer_handle_transient_invoke(
        &mut self,
        client_id: ClientId,
        transient_id: u64,
        buf_id: BufferId,
        command: &str,
        point: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let (target_buf_id, sticky) = {
            let mut sync = host.sync.lock().unwrap();
            let Some(entry) = sync.pending_transients.get(&transient_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("unknown or expired transient {transient_id}"),
                    client_op_id: None,
                }];
            };
            if entry.client_id != client_id {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "transient belongs to another client".into(),
                    client_op_id: None,
                }];
            }
            if !entry.allowed_commands.contains(command) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("command '{command}' is not in transient {transient_id}"),
                    client_op_id: None,
                }];
            }
            let target_buf_id = if buf_id != 0 { buf_id } else { entry.buf_id };
            let sticky = entry.sticky;
            if !sticky {
                sync.pending_transients.remove(&transient_id);
            }
            (target_buf_id, sticky)
        };

        let expr = format!("({command})");
        self.multiplexer_eval_and_intercept(
            client_id,
            target_buf_id,
            Some(point),
            &expr,
            Some((transient_id, sticky)),
            cx,
        )
    }

    pub(super) fn multiplexer_handle_transient_dismiss(
        &mut self,
        client_id: ClientId,
        transient_id: u64,
    ) {
        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            if sync
                .pending_transients
                .get(&transient_id)
                .is_some_and(|e| e.client_id == client_id)
            {
                sync.pending_transients.remove(&transient_id);
            }
        }
    }

    pub(super) fn multiplexer_handle_prompt_response(
        &mut self,
        client_id: ClientId,
        perms: &PeerPermissions,
        prompt_id: u64,
        answer: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = &self.multiplexer_host else {
            return Vec::new();
        };
        let entry = host.sync.lock().unwrap().pending_prompts.remove(&prompt_id);
        let Some(entry) = entry else {
            return Vec::new();
        };
        if entry.client_id() != client_id {
            return Vec::new();
        }
        let Some(ans) = answer else {
            return Vec::new();
        };
        match entry {
            PendingRemotePrompt::Minibuffer {
                buf_id,
                tab_group_id,
                allow_layout_changes,
                kind,
                callback,
                ..
            } => {
                if callback.is_empty() {
                    return Vec::new();
                }
                let final_ans = if kind == PromptKind::Confirm {
                    if matches!(
                        ans.trim().to_ascii_lowercase().as_str(),
                        "y" | "yes" | "true" | "1"
                    ) {
                        "yes".to_string()
                    } else {
                        "no".to_string()
                    }
                } else {
                    ans
                };
                let expr = format!("({callback} {final_ans:?})");
                self.multiplexer_eval_and_intercept_ex(
                    client_id,
                    buf_id,
                    None,
                    &expr,
                    None,
                    tab_group_id,
                    allow_layout_changes,
                    cx,
                )
            }
            PendingRemotePrompt::HelmChoice {
                buf_id,
                tab_group_id,
                allow_layout_changes,
                candidate_callbacks,
                default_callback,
                execute_command,
                ..
            } => {
                if let Some(cb) = candidate_callbacks.get(&ans) {
                    let expr = format!("({cb} {ans:?})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else if !default_callback.is_empty() {
                    let expr = format!("({default_callback} {ans:?})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else if execute_command {
                    if !perms.can_eval_commands {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::Forbidden,
                            message: "command evaluation requires owner permissions".into(),
                            client_op_id: None,
                        }];
                    }
                    let expr = format!("({ans})");
                    self.multiplexer_eval_and_intercept_ex(
                        client_id,
                        buf_id,
                        None,
                        &expr,
                        None,
                        tab_group_id,
                        allow_layout_changes,
                        cx,
                    )
                } else {
                    Vec::new()
                }
            }
        }
    }
}
