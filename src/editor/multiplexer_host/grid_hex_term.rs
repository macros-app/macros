//! Host grid mutations, hex edits, and terminal resize ownership/handoff.

use super::*;

impl Editor {
    pub(super) fn multiplexer_apply_grid_op(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: GridMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let Some(doc) = self.doc_by_id_mut(buf_id) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: Some(client_op_id),
            }];
        };
        if !sync_arc.lock().unwrap().is_buffer_allowed(doc) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "buffer is private".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        if doc.read_only {
            return vec![ServerMsg::Error {
                code: ErrorCode::ReadOnlyOrNarrowed,
                message: "grid buffer is read-only".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        let Some(grid) = doc.grid.as_deref_mut() else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "buffer is not a grid".into(),
                client_op_id: Some(client_op_id),
            }];
        };

        let sheet_count = grid.wb.sheets().len();
        let req_sheet = match &op {
            GridMutation::SetCell { sheet, .. }
            | GridMutation::ClearRange { sheet, .. }
            | GridMutation::InsertRows { sheet, .. }
            | GridMutation::DeleteRows { sheet, .. }
            | GridMutation::InsertCols { sheet, .. }
            | GridMutation::DeleteCols { sheet, .. }
            | GridMutation::SortCol { sheet, .. }
            | GridMutation::SetCellStyle { sheet, .. }
            | GridMutation::RenameSheet { sheet, .. }
            | GridMutation::DeleteSheet { sheet } => Some(*sheet),
            GridMutation::AddSheet { .. } => None,
        };
        if let Some(s) = req_sheet
            && s >= sheet_count
        {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("sheet index {s} out of range (sheets={sheet_count})"),
                client_op_id: Some(client_op_id),
            }];
        }

        let Some(sheet_idx) = req_sheet else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "sheet add/delete requires workbook command".into(),
                client_op_id: Some(client_op_id),
            }];
        };
        let Some(outcome) = apply_grid_sheet_mutation(
            &mut grid.wb,
            &mut grid.formats,
            sheet_idx,
            op,
            grid::formula::stored_input,
        ) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "sheet add/delete requires workbook command".into(),
                client_op_id: Some(client_op_id),
            }];
        };
        if outcome.saw_formula {
            grid.had_formulas = true;
        }
        let mut changed_coords = outcome.changed_coords;
        let invalidate_viewport = outcome.invalidate_viewport;
        let meta_changed = outcome.meta_changed;

        // Recompute formulas if any exist on the sheet, collecting dependent cells.
        if grid.had_formulas || grid.formulas.formula_count() > 0 {
            let src = sheets::WorkbookSource::with_other_sheets(
                &grid.wb,
                sheet_idx,
                &grid.xlsx.other_sheets,
            );
            if invalidate_viewport {
                grid.formulas.rebuild(&src);
            } else {
                grid.formulas.cells_changed(&src, &changed_coords);
            }
            grid.formulas.recalc(&src, None);
            let formula_coords: Vec<(usize, usize)> = grid.formulas.positions().collect();
            for coord in formula_coords {
                if !changed_coords.contains(&coord) {
                    changed_coords.push(coord);
                }
            }
        }

        doc.modified = true;
        let modified = doc.modified;
        let read_only = doc.read_only;
        let cells: Vec<WireGridCell> = changed_coords
            .into_iter()
            .map(|(r, c)| wire_grid_cell(grid, sheet_idx, r, c))
            .collect();
        let meta = meta_changed.then(|| build_grid_meta(grid, modified, read_only));

        let rev =
            sync_arc
                .lock()
                .unwrap()
                .buf_state(buf_id)
                .rev_log
                .push(client_id, vec![], vec![]);

        let delta = GridAppliedDelta {
            sheet: sheet_idx,
            cells,
            meta,
            invalidate_viewport,
        };
        hub.broadcast_to_subscribers_except(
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
        cx.notify();
        vec![ServerMsg::GridDelta {
            buf_id,
            rev,
            origin_client: client_id,
            ack_client_op: Some(client_op_id),
            delta,
        }]
    }

    // ── Hex mutations by BufferId ───────────────────────────────────────────

    pub(super) fn multiplexer_apply_hex_edit(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        client_op_id: u64,
        op: HexMutation,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return Vec::new();
        };
        let hub = host.hub.clone();
        let sync_arc = host.sync.clone();

        let Some(doc) = self.doc_by_id_mut(buf_id) else {
            return vec![ServerMsg::Error {
                code: ErrorCode::BufferNotFound,
                message: format!("buffer {buf_id} not found"),
                client_op_id: Some(client_op_id),
            }];
        };
        if !sync_arc.lock().unwrap().is_buffer_allowed(doc) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Forbidden,
                message: "buffer is private".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        if doc.read_only {
            return vec![ServerMsg::Error {
                code: ErrorCode::ReadOnlyOrNarrowed,
                message: "hex buffer is read-only".into(),
                client_op_id: Some(client_op_id),
            }];
        }
        let Some(hex) = doc.hex.as_deref_mut() else {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "buffer is not a hex buffer".into(),
                client_op_id: Some(client_op_id),
            }];
        };

        let decoded = match op.decode_checked(crate::multiplexer::MAX_EDIT_BYTES) {
            Ok(d) => d,
            Err((code, message)) => {
                return vec![ServerMsg::Error {
                    code,
                    message,
                    client_op_id: Some(client_op_id),
                }];
            }
        };
        let cursor = hex.view.cursor;
        match decoded {
            crate::multiplexer::protocol::DecodedHexMutation::Overwrite { offset, bytes } => {
                let start = offset.min(hex.data.len());
                let remove = bytes.len().min(hex.data.len().saturating_sub(start));
                hex.data.splice(start, remove, &bytes, cursor);
            }
            crate::multiplexer::protocol::DecodedHexMutation::Insert { offset, bytes } => {
                let start = offset.min(hex.data.len());
                hex.data.splice(start, 0, &bytes, cursor);
            }
            crate::multiplexer::protocol::DecodedHexMutation::Delete { offset, len } => {
                let start = offset.min(hex.data.len());
                let remove = len.min(hex.data.len().saturating_sub(start));
                hex.data.splice(start, remove, &[], cursor);
            }
        }
        let new_len = hex.data.len();
        doc.modified = hex.data.modified();

        let rev =
            sync_arc
                .lock()
                .unwrap()
                .buf_state(buf_id)
                .rev_log
                .push(client_id, vec![], vec![]);

        hub.broadcast_to_subscribers_except(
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
        cx.notify();
        vec![ServerMsg::HexDelta {
            buf_id,
            rev,
            origin_client: client_id,
            ack_client_op: Some(client_op_id),
            op,
            new_len,
        }]
    }

    // ── Terminal resize with configurable policy ────────────────────────────

    pub(super) fn multiplexer_resize_terminal_buf(
        &mut self,
        buf_id: BufferId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.doc_by_id(buf_id).map(|d| d.name.clone()) else {
            return;
        };
        let cell_w = (f32::from(self.char_width).max(1.0)) as u16;
        let cell_h = (f32::from(self.line_height).max(1.0)) as u16;
        let resized_tid = self
            .terminals
            .values_mut()
            .find(|t| t.buffer_name == name)
            .and_then(|term| {
                let before = term.size();
                term.resize(cols as usize, rows as usize, cell_w, cell_h);
                (term.size() != before).then_some(term.id)
            });
        if let Some(tid) = resized_tid {
            self.multiplexer_host_on_terminal_wakeup(tid, cx);
            cx.notify();
        }
    }

    /// Update the live terminal resize policy and immediately reconcile any
    /// tracked terminals to the new policy's target dimensions.
    pub(in crate::editor) fn multiplexer_host_set_resize_policy(
        &mut self,
        policy: TerminalResizePolicy,
        cx: &mut Context<Self>,
    ) {
        let resizes: Vec<(BufferId, u16, u16)> = {
            let Some(host) = &self.multiplexer_host else {
                return;
            };
            let mut sync = host.sync.lock().unwrap();
            sync.resize_policy = policy;
            sync.buffers
                .iter()
                .filter_map(|(&buf_id, state)| {
                    state
                        .term_resize
                        .current_target(policy)
                        .map(|(c, r)| (buf_id, c, r))
                })
                .collect()
        };
        for (buf_id, c, r) in resizes {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    /// Route a desktop GUI terminal pane's layout fit through the multiplexer
    /// resize tracker so routine repaints never clobber an active remote client.
    pub(in crate::editor) fn multiplexer_host_on_local_term_fit(
        &mut self,
        term_id: u64,
        cols: usize,
        rows: usize,
        cell_w: u16,
        cell_h: u16,
    ) -> bool {
        let Some(host) = &self.multiplexer_host else {
            if let Some(t) = self.terminals.get_mut(&term_id) {
                let before = t.size();
                t.resize(cols, rows, cell_w, cell_h);
                return t.size() != before;
            }
            return false;
        };
        let Some(buf_name) = self.terminals.get(&term_id).map(|t| t.buffer_name.clone()) else {
            return false;
        };
        let Some(doc) = self.doc_by_name(&buf_name) else {
            return false;
        };
        let buf_id = doc.id;
        let target = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                Some((
                    cols.clamp(1, u16::MAX as usize) as u16,
                    rows.clamp(1, u16::MAX as usize) as u16,
                ))
            } else {
                let policy = sync.resize_policy;
                sync.buf_state(buf_id).term_resize.on_host_fit(
                    policy,
                    cols.clamp(1, u16::MAX as usize) as u16,
                    rows.clamp(1, u16::MAX as usize) as u16,
                )
            }
        };
        let Some((c, r)) = target else {
            return false;
        };
        if let Some(t) = self.terminals.get_mut(&term_id) {
            let before = t.size();
            t.resize(c as usize, r as usize, cell_w, cell_h);
            return t.size() != before;
        }
        false
    }

    /// Called when the local desktop user interacts (types, pastes, clicks) in
    /// local terminal `term_id`: under `Active` policy, hands PTY sizing back
    /// to the desktop pane's measured dimensions.
    pub(in crate::editor) fn multiplexer_host_on_local_term_interaction(
        &mut self,
        term_id: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.multiplexer_host else {
            return;
        };
        let Some(buf_name) = self.terminals.get(&term_id).map(|t| t.buffer_name.clone()) else {
            return;
        };
        let Some(doc) = self.doc_by_name(&buf_name) else {
            return;
        };
        let buf_id = doc.id;
        let target = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let policy = sync.resize_policy;
            sync.buf_state(buf_id)
                .term_resize
                .on_host_interaction(policy)
        };
        if let Some((c, r)) = target {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    /// Called when remote `client_id` interacts with terminal `buf_id`: under
    /// `Active` policy, reclaims PTY sizing to that client's last reported size.
    pub(super) fn multiplexer_host_on_remote_term_interaction(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) {
        let target = self.multiplexer_host.as_ref().and_then(|host| {
            let mut sync = host.sync.lock().unwrap();
            let policy = sync.resize_policy;
            sync.buffers
                .get_mut(&buf_id)
                .and_then(|state| state.term_resize.on_remote_interaction(policy, client_id))
        });
        if let Some((c, r)) = target {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    pub(super) fn multiplexer_apply_term_resize(
        &mut self,
        client_id: ClientId,
        buf_id: BufferId,
        cols: u16,
        rows: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.multiplexer_host.as_ref() else {
            return;
        };
        let Some(doc) = self.doc_by_id(buf_id) else {
            return;
        };
        let target_size = {
            let mut sync = host.sync.lock().unwrap();
            if !sync.is_buffer_allowed(doc) {
                return;
            }
            let policy = sync.resize_policy;
            sync.buf_state(buf_id)
                .term_resize
                .on_remote_resize(policy, client_id, cols, rows)
        };
        if let Some((c, r)) = target_size {
            self.multiplexer_resize_terminal_buf(buf_id, c, r, cx);
        }
    }

    // ── Special buffer actions + non-hijacking prompt/transient forwarding ─
}
