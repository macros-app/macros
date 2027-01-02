//! Grid command dispatch, Scheme `GridOp` mutations, `:ex`, and search.

use gpui::Context;

use super::super::*;
use super::*;
use sheets::formula::refs::Axis;
use sheets::grid::cellfmt::{self, CellFmt, NumCode};
use sheets::grid::cmd::{GridCmd, GridInvocation, GridOp};
use sheets::grid::style::RuleTest;
use sheets::grid::view::{SelKind, cell_name, parse_address};

impl Editor {
    // --- After every command --------------------------------------------------

    /// Bring everything that mirrors grid state up to date: the document's
    /// `modified` flag (mode line `**`, kill/quit prompts), the mode line's
    /// range summary, and — when the formula bar is hidden — the echo area.
    pub(in crate::editor) fn grid_after(&mut self, cx: &mut Context<Self>) {
        // An undo or redo of a sheet operation: carry it out workbook-wide.
        self.grid_sheet_replays(cx);
        if self
            .active
            .grid
            .as_deref_mut()
            .is_some_and(|g| std::mem::take(&mut g.layout_moved))
        {
            self.grid_persist_view();
        }
        if let Some(g) = self.active.grid.as_deref_mut()
            && g.wb.take_refused_growth()
        {
            self.echo(
                format!(
                    "Not written: that would stretch the sheet past {} cells",
                    group_thousands(sheets::grid::model::MAX_CELLS as f64)
                ),
                cx,
            );
        }
        self.grid_formulas_after(cx);
        // Other open sheets of a workbook read this one's values.
        self.grid_sync_sheets_from(vec![None], cx);
        self.grid_fire_changes();
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        let dropped = g.refilter_if_reshaped();
        g.refresh_derived();
        if !g.row_shown(g.view.cursor.0) {
            let (r, c) = g.view.cursor;
            g.move_to(r, c, g.view.anchor.is_some());
        }
        g.summary = g.range_summary();
        let sel = (g.view.cursor, g.view.anchor, g.view.sel_kind);
        let sel_changed = g.hook_sel.replace(sel) != Some(sel);
        let modified = g.modified();
        let bar_visible = g.view.bar_visible;
        let (name, content) = g.bar_text();
        self.active.modified = modified;
        if !bar_visible {
            let content = content.replace('\n', "↵");
            self.grid_set_echo(if content.is_empty() {
                name.into()
            } else {
                format!("{name}  │  {content}").into()
            });
        } else if self
            .grid_ui
            .echo
            .as_ref()
            .is_some_and(|e| *e == self.status)
        {
            self.status = SharedString::default();
            self.grid_ui.echo = None;
        }
        if let Some(msg) = dropped {
            self.echo(msg, cx);
        }
        // Typing a formula: the name dropdown, and the argument being typed.
        self.grid_refresh_completion();
        if let Some(hint) = self.grid_formula_hint() {
            self.grid_set_echo(hint.into());
        }
        if sel_changed {
            self.grid_fire_selection_changed();
        }
        cx.notify();
    }

    /// Show `line` in the echo area as the grid's own. Only an echo the grid
    /// itself put there (or none) is replaced, so an error or other message
    /// isn't wiped by the next cursor move. Not logged to *Messages* —
    /// cursor moves would flood it.
    fn grid_set_echo(&mut self, line: SharedString) {
        let ours = self.status.is_empty()
            || self
                .grid_ui
                .echo
                .as_ref()
                .is_some_and(|e| *e == self.status);
        if ours {
            self.status = line.clone();
            self.grid_ui.echo = Some(line);
        }
    }

    /// Call `grid-selection-changed-hook` functions (no arguments; they read
    /// `(grid-cursor)` / `(grid-selection)`). Free when nothing is hooked.
    fn grid_fire_selection_changed(&mut self) {
        let Some(functions) = self
            .hooks
            .get("grid-selection-changed-hook")
            .filter(|f| !f.is_empty())
            .cloned()
        else {
            return;
        };
        self.publish_point();
        for function in functions {
            self.script.dispatch_action(&function, None);
        }
    }

    /// Call `grid-cell-changed-hook` functions with the cells the user just
    /// changed, as one list `((row col old new) …)` per command. Edits made
    /// by Scheme itself (`grid-set-cell`, …) don't fire it, so a hook that
    /// writes cells can't loop.
    fn grid_fire_changes(&mut self) {
        let Some(changes) = self
            .active
            .grid
            .as_deref_mut()
            .map(|g| std::mem::take(&mut g.changed))
            .filter(|c| !c.is_empty())
        else {
            return;
        };
        let Some(functions) = self
            .hooks
            .get("grid-cell-changed-hook")
            .filter(|f| !f.is_empty())
            .cloned()
        else {
            return;
        };
        // Bounded: a paste of a million cells shouldn't build a million-
        // element list on the Scheme thread.
        const MAX: usize = 10_000;
        let list = changes
            .iter()
            .take(MAX)
            .map(|(r, c, old, new)| {
                format!(
                    "(list {r} {c} {} {})",
                    super::vim::steel_quote(old),
                    super::vim::steel_quote(new)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        self.publish_point();
        for function in functions {
            self.script
                .dispatch(&format!("({function} (list {list}))"), false);
        }
    }

    /// Fire `grid-load-hook` with the buffer name (after a grid opens).
    pub(in crate::editor) fn grid_fire_load(&mut self) {
        let name = self.active.name.clone();
        self.publish_point();
        self.run_hook_arg("grid-load-hook", &name);
    }

    /// Apply a [`GridOp`] from the Scheme API to the active grid.
    pub(in crate::editor) fn grid_op(&mut self, op: GridOp, cx: &mut Context<Self>) {
        use GridOp::*;
        if self.active.read_only
            && matches!(
                op,
                AddSheet(_) | RenameSheet { .. } | DeleteSheet(_) | MoveSheet(_) | NumberFormat(_)
            )
        {
            self.echo("Buffer is read-only", cx);
            return;
        }
        let op = match op {
            OpenSheet(name) => return self.grid_open_sheet(&name, cx),
            AddSheet(name) => return self.grid_add_sheet(&name, cx),
            RenameSheet { from, to } => return self.grid_rename_sheet(&from, &to, cx),
            DeleteSheet(name) => return self.grid_delete_sheet(&name, cx),
            MoveSheet(by) => return self.grid_move_sheet(by, cx),
            NumberFormat(code) => return self.grid_format(GridCmd::FormatGeneral, Some(&code), cx),
            op => op,
        };
        let Some(g) = self.active.grid.as_deref_mut() else {
            self.echo("grid: the current buffer is not a grid", cx);
            return;
        };
        let data = matches!(
            op,
            SetCells(_)
                | InsertRows { .. }
                | DeleteRows { .. }
                | InsertCols { .. }
                | DeleteCols { .. }
                | Sort { .. }
                | RemoveDuplicates(_)
        );
        if self.active.read_only && (data || matches!(op, CellFormat { .. } | ClearCellFormats)) {
            self.echo("Buffer is read-only", cx);
            return;
        }
        if data && g.loading.is_some() {
            self.echo(
                "grid: still loading — editing is available once it finishes",
                cx,
            );
            return;
        }
        let mut error: Option<String> = None;
        let mut persist = false;
        match op {
            SetCells(cells) => {
                let total = cells.len();
                let edits: Vec<(usize, usize, String)> = cells
                    .into_iter()
                    .filter_map(|(r, c, t)| Some((r?, c?, super::formula::stored_input(&t))))
                    .collect();
                if edits.len() < total {
                    error = Some(format!(
                        "grid-set-cell: {} cell(s) with an invalid row/column skipped",
                        total - edits.len()
                    ));
                }
                if !edits.is_empty() {
                    g.model_op(|wb| wb.set_cells(SHEET, &edits));
                }
            }
            InsertRows { at, n }
            | DeleteRows { at, n }
            | InsertCols { at, n }
            | DeleteCols { at, n }
                if at.is_none() || n == 0 =>
            {
                if at.is_none() {
                    error = Some("grid: invalid row/column index".into());
                }
            }
            InsertRows { at: Some(at), n } => {
                g.model_op(|wb| wb.insert_rows(SHEET, at, n));
            }
            DeleteRows { at: Some(at), n } => {
                g.model_op(|wb| wb.delete_rows(SHEET, at, n));
            }
            InsertCols { at: Some(at), n } => {
                g.model_op(|wb| wb.insert_cols(SHEET, at, n));
            }
            DeleteCols { at: Some(at), n } => {
                g.model_op(|wb| wb.delete_cols(SHEET, at, n));
            }
            InsertRows { .. } | DeleteRows { .. } | InsertCols { .. } | DeleteCols { .. } => {}
            Sort {
                col: Some(col),
                descending,
                kind,
            } => {
                let header = g.wb.header(SHEET);
                g.model_op(|wb| wb.sort_by_column_as(SHEET, col, descending, header, kind));
            }
            Sort { col: None, .. } => error = Some("grid-sort: invalid column".into()),
            MoveTo {
                row: Some(r),
                col: Some(c),
            } => {
                g.deselect();
                g.move_to(r, c, false);
            }
            MoveTo { .. } => error = Some("grid-move-to: invalid row/column".into()),
            Select {
                r0: Some(r0),
                c0: Some(c0),
                r1: Some(r1),
                c1: Some(c1),
            } => {
                g.deselect();
                g.move_to(r0, c0, false);
                g.view.anchor = Some((r0, c0));
                g.view.sel_kind = SelKind::Cells;
                g.move_to(r1, c1, true);
            }
            Select { .. } => error = Some("grid-select-range: invalid row/column".into()),
            ColumnWidth { px, .. } | RowHeight { px, .. } if !px.is_finite() => {
                error = Some("grid: size must be a number of pixels".into());
            }
            Zoom(pct) if !pct.is_finite() => {
                error = Some("grid-set-zoom: zoom must be a percentage".into());
            }
            ColumnWidth { col: Some(c), px } => {
                g.resize(Axis::Cols, c, px.max(0.0));
                persist = true;
            }
            RowHeight { row: Some(r), px } => {
                g.resize(Axis::Rows, r, px.max(0.0));
                persist = true;
            }
            ColumnWidth { .. } | RowHeight { .. } => {
                error = Some("grid: invalid row/column index".into());
            }
            Freeze(n) => {
                // No more rows than the data has.
                g.view.frozen_rows = n.min(g.used().0);
                g.view.scroll_y = 0.0;
                g.view.reveal_cursor();
                persist = true;
            }
            FreezeCols(n) => {
                // No more columns than the data has.
                g.view.frozen_cols = n.min(g.used().1);
                g.view.scroll_x = 0.0;
                g.view.reveal_cursor();
                persist = true;
            }
            SetHeader(on) => {
                g.wb.set_header(SHEET, on);
                persist = true;
            }
            Zoom(pct) => {
                g.view.zoom = ((pct / 100.0) as f32).clamp(0.1, 4.0);
                g.view.reveal_cursor();
                persist = true;
            }
            ReadRange { range, callback } => {
                let Some((a, b)) = parse_address(&range) else {
                    self.echo(format!("grid-read-range: not a range: {range}"), cx);
                    return;
                };
                if callback.is_empty() {
                    self.echo("grid-read-range: needs a callback function name", cx);
                    return;
                }
                let b = b.unwrap_or(a);
                let (r0, r1) = (a.0.min(b.0), a.0.max(b.0));
                let (c0, c1) = (a.1.min(b.1), a.1.max(b.1));
                let cells = (r1 - r0 + 1).saturating_mul(c1 - c0 + 1);
                const MAX_CELLS: usize = 200_000;
                if cells > MAX_CELLS {
                    self.echo(
                        format!(
                            "grid-read-range: {cells} cells is over the {MAX_CELLS}-cell limit"
                        ),
                        cx,
                    );
                    return;
                }
                let rows = (r0..=r1)
                    .map(|r| {
                        let row = (c0..=c1)
                            .map(|c| super::vim::steel_quote(g.cell(r, c)))
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("(list {row})")
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                self.publish_point();
                self.script
                    .dispatch(&format!("({callback} (list {rows}))"), false);
                return;
            }
            ColumnFace { col: Some(c), face } => g.style.set_column_face(c, &face),
            FormatColumn {
                col: Some(c),
                format,
            } => {
                if let Err(e) = g.style.set_format(c, &format) {
                    error = Some(format!("grid-format-column: {e}"));
                }
            }
            ColumnFace { col: None, .. } | FormatColumn { col: None, .. } => {
                error = Some("grid: invalid column".into());
            }
            HighlightRule {
                col,
                op,
                value,
                face,
                row,
            } => {
                let name = if row {
                    "grid-row-highlight-rule"
                } else {
                    "grid-highlight-rule"
                };
                let added = RuleTest::parse(&op, &value).and_then(|test| {
                    g.style.add_rule(sheets::grid::style::Rule {
                        row,
                        ..sheets::grid::style::Rule::new(col, test, face)
                    })
                });
                match added {
                    Ok(()) => g.refresh_derived(),
                    Err(e) => error = Some(format!("{name}: {e}")),
                }
            }
            ClearStyles => g.style.clear(),
            CellFace {
                row: Some(r),
                col: Some(c),
                face,
            } => g.style.set_cell_face(r, c, &face),
            CellFace { .. } => error = Some("grid-set-cell-face: invalid row/column".into()),
            ClearCellFaces => g.style.clear_cell_faces(),
            CellFormat {
                row: Some(r),
                col: Some(c),
                bold,
                text,
                fill,
                num,
                wrap,
                bad_color: None,
            } => {
                let num = num.map(|n| NumCode::intern(cellfmt::preset_code(&n)));
                g.format_cells([(r, c)], |f| CellFmt {
                    bold: bold.unwrap_or(f.bold),
                    text: text.unwrap_or(f.text),
                    fill: fill.unwrap_or(f.fill),
                    num: num.unwrap_or(f.num),
                    wrap: wrap.unwrap_or(f.wrap),
                });
            }
            CellFormat {
                bad_color: Some(name),
                ..
            } => {
                let names = sheets::grid::cellfmt::COLORS.join(" ");
                error = Some(format!(
                    "grid: unknown color {name:?} (one of: {names}, or #f)"
                ));
            }
            CellFormat { .. } => error = Some("grid: invalid row/column".into()),
            OpenSheet(_)
            | AddSheet(_)
            | RenameSheet { .. }
            | DeleteSheet(_)
            | MoveSheet(_)
            | NumberFormat(_) => unreachable!("handled above"),
            ClearCellFormats => {
                let all: Vec<(usize, usize)> = g.formats.positions().collect();
                g.format_cells(all, |_| CellFmt::default());
            }
            Stripe(face) => g.style.stripe = face.filter(|f| !f.is_empty()),
            HeaderFace(face) => g.style.header_face = (!face.is_empty()).then_some(face),
            Align {
                col: Some(c),
                align,
            } => match sheets::grid::style::Align::parse(&align) {
                Ok(a) => g.style.set_align(c, a),
                Err(e) => error = Some(format!("grid-column-align: {e}")),
            },
            Align { col: None, .. } => error = Some("grid-column-align: invalid column".into()),
            HideColumn {
                col: Some(c),
                hidden,
            } => {
                g.set_cols_hidden([c], hidden);
                if hidden && g.view.cursor.1 == c {
                    let (r, c) = g.view.cursor;
                    g.move_to(r, c, false);
                }
                persist = true;
            }
            HideColumn { col: None, .. } => error = Some("grid-hide-column: invalid column".into()),
            Filter {
                col: Some(c),
                op,
                value,
            } => match RuleTest::parse(&op, &value) {
                Ok(test) if test.columnar() => {
                    error = Some(format!("grid-filter: {op} can't filter rows"));
                }
                Ok(test) => {
                    let label = format!("{}{op}{value}", view::col_name(c));
                    g.filters.push(RowFilter::Test {
                        col: c,
                        test,
                        label,
                    });
                    g.apply_filters();
                    let (r, c) = g.view.cursor;
                    g.move_to(r, c, false);
                }
                Err(e) => error = Some(format!("grid-filter: {e}")),
            },
            Filter { col: None, .. } => error = Some("grid-filter: invalid column".into()),
            Choices {
                col: Some(c),
                values,
            } => {
                if values.is_empty() {
                    g.choices.remove(&c);
                } else {
                    g.choices.insert(c, values);
                }
            }
            Choices { col: None, .. } => error = Some("grid-column-choices: invalid column".into()),
            RemoveDuplicates(names) => {
                use sheets::grid::cmd::ColName;
                let mut keys = Vec::new();
                for name in names.iter().flatten() {
                    match name {
                        ColName::Index(c) if *c < g.used().1 => keys.push(*c),
                        ColName::Name(n) if g.find_column(n).is_some() => {
                            keys.extend(g.find_column(n));
                        }
                        ColName::Index(c) => error = Some(format!("no column {c}")),
                        ColName::Name(n) => error = Some(format!("no column {n:?}")),
                    }
                }
                // Echoed below, like an error.
                error = match error {
                    Some(e) => Some(format!("grid-remove-duplicates: {e}")),
                    None => Some(match g.remove_duplicates(names.map(|_| keys)) {
                        Ok(msg) | Err(msg) => msg,
                    }),
                };
            }
        }
        if persist {
            self.grid_persist_view();
        }
        if let Some(e) = error {
            self.echo(e, cx);
        }
        self.grid_after(cx);
    }

    pub(in crate::editor) fn grid_persist_view(&self) {
        if let (Some(path), Some(g)) = (&self.active.path, self.active.grid.as_deref()) {
            store_sidecar(path, g);
        }
    }

    // --- Commands -----------------------------------------------------------------

    /// Route grid commands, and intercept the generic commands that mean
    /// something different in a grid (undo, save, clipboard, …) so every way
    /// of invoking them — keys, `M-x`, menus — does the grid thing.
    pub(in crate::editor) fn cmd_grid(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        // Edits made while a Scheme command batch applies share one undo
        // step (the batch opened an undo group; see `apply_script_outcome`).
        // Only for this command: an edit made later some other way (typing
        // in a cell) must not join the batch's step.
        let batch = self.undo_grouping.batch();
        if let Some(g) = self.active.grid.as_deref_mut() {
            g.history.batch = batch;
        }
        let result = self.cmd_grid_inner(command, cx);
        if let Some(g) = self.active.grid.as_deref_mut() {
            g.history.batch = None;
        }
        result
    }

    fn cmd_grid_inner(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand as E;
        match command {
            E::GridOp(op) => self.grid_op(op, cx),
            E::Grid(inv) => self.grid_invoked(inv, cx),
            E::GridRegisterFunction {
                name,
                source,
                helper,
            } => self.grid_register_function(name, source, helper, cx),
            E::GridOption(opt) => {
                use sheets::grid::cmd::GridOption as O;
                match opt {
                    O::DefaultColumnWidth(px) if px.is_finite() && px > 0.0 => {
                        self.grid_ui.opts.default_col_width = px
                    }
                    O::MaxAutofitWidth(px) if px.is_finite() && px > 0.0 => {
                        self.grid_ui.opts.max_autofit_width = px
                    }
                    O::DefaultColumnWidth(_) | O::MaxAutofitWidth(_) => {
                        self.echo("grid: a width must be a positive number of pixels", cx)
                    }
                    O::AutoHeader(h) => self.grid_ui.opts.auto_header = h,
                    O::FunctionTimeout(secs) if secs.is_finite() && secs >= 1.0 => {
                        self.grid_set_function_timeout(secs as u64)
                    }
                    O::FunctionTimeout(_) => {
                        self.echo("grid-function-timeout: give a number of seconds (≥ 1)", cx)
                    }
                    O::TruncateIndicator(s) => self.grid_ui.opts.truncate_indicator = s,
                }
                cx.notify();
            }
            E::GridExtensions(exts) => {
                self.grid_ui.extensions = exts
                    .into_iter()
                    .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                    .collect();
            }
            E::GridGotoAddress(addr) => self.grid_goto_address(&addr, cx),
            other if self.active.grid.is_some() => match other {
                E::Undo => self.grid_command(GridCmd::Undo, cx),
                E::Redo => self.grid_command(GridCmd::Redo, cx),
                E::SaveBuffer => self.grid_save(cx),
                E::RevertBuffer => self.grid_revert(cx),
                E::ClipboardCopy | E::KillRingSave if self.grid_edit_selection().is_some() => {
                    if let Some(text) = self.grid_edit_selection() {
                        self.set_clipboard(&text, cx);
                    }
                }
                E::ClipboardCut | E::KillRegion if self.grid_edit_selection().is_some() => {
                    if let Some(text) = self.grid_edit_selection() {
                        self.set_clipboard(&text, cx);
                    }
                    self.grid_caret_edit(|e| _ = e.delete_selection(), cx);
                }
                E::MarkWholeBuffer if self.grid_editing() => {
                    self.grid_caret_edit(CellEdit::select_all, cx)
                }
                E::ClipboardCopy | E::KillRingSave => self.grid_command(GridCmd::Yank, cx),
                E::YankPop => self.grid_command(GridCmd::YankPop, cx),
                E::Recenter => self.grid_command(GridCmd::Recenter, cx),
                E::ExchangePointAndMark => self.grid_command(GridCmd::ExchangeAnchor, cx),
                E::KillLine => self.grid_command(GridCmd::KillToRowEnd, cx),
                E::IsearchForward => self.grid_command(GridCmd::SearchForward, cx),
                E::IsearchBackward => self.grid_command(GridCmd::SearchBackward, cx),
                E::ClipboardCut | E::KillRegion => self.grid_command(GridCmd::Cut, cx),
                E::ClipboardPaste | E::Yank => {
                    if self.grid_editing() {
                        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                            self.grid_edit_input(&text, cx);
                        }
                    } else {
                        self.grid_command(GridCmd::Paste, cx);
                    }
                }
                E::MarkWholeBuffer => self.grid_command(GridCmd::SelectAll, cx),
                E::KeyboardQuit => {
                    if self.grid_editing() {
                        self.grid_cancel_edit(cx);
                    } else {
                        self.grid_command(GridCmd::SelectCancel, cx);
                    }
                    self.pending_keys.clear();
                    self.status = SharedString::default();
                }
                other => return Err(other),
            },
            other => return Err(other),
        }
        Ok(())
    }

    /// A grid command from the command router: the few that mean something
    /// outside a grid (or switch into one) here, the rest on the active grid.
    fn grid_invoked(&mut self, inv: GridInvocation, cx: &mut Context<Self>) {
        match inv.cmd {
            GridCmd::GridMode => self.grid_mode_from_text(cx),
            GridCmd::ToggleView => {
                if self.active.grid.is_some() {
                    self.grid_view_as_text(cx);
                } else {
                    self.grid_mode_from_text(cx);
                }
            }
            GridCmd::CellPopupCommit => self.grid_cell_popup_finish(true, cx),
            GridCmd::CellPopupAbort => self.grid_cell_popup_finish(false, cx),
            GridCmd::OrgTableToGrid => self.org_table_to_grid(cx),
            _ if self.active.grid.is_none() => self.echo("Not a grid buffer", cx),
            GridCmd::Recalculate => self.grid_recalculate(cx),
            _ => self.grid_command(inv, cx),
        }
    }

    /// Apply one grid command to the active grid. The invocation's count
    /// (0 = none) is read by count-aware commands; others repeat.
    pub(in crate::editor) fn grid_command(
        &mut self,
        inv: impl Into<GridInvocation>,
        cx: &mut Context<Self>,
    ) {
        use GridCmd::*;
        let GridInvocation { cmd, count, flag } = inv.into();
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        if !matches!(
            cmd,
            Paste | PasteValues | PasteFormats | PasteTranspose | YankPop
        ) {
            g.yank = None;
        }
        if !matches!(cmd, TracePrecedents | TraceDependents) {
            g.view.trace.clear();
        }
        if cmd != Recenter {
            g.recenter_phase = 0;
        }
        if !cmd.keeps_cursors() {
            g.view.cursors.clear();
        }
        let opens_editor = matches!(cmd, EditStart | EditEnd | EditReplace | EditPopup);
        if self.active.read_only
            && (cmd.edits() || opens_editor || matches!(cmd, CompleteCell | Undo | Redo | Repeat))
        {
            self.echo("Buffer is read-only", cx);
            return;
        }
        if g.loading.is_some() && (cmd.edits() || opens_editor) {
            self.echo("Still loading — editing is available once it finishes", cx);
            return;
        }
        // Count-aware: run once with the count as an argument.
        if !matches!(cmd, GotoLastRow | GotoColumn) && count > 1 {
            for _ in 0..count.min(10_000) {
                self.grid_command(cmd, cx);
            }
            return;
        }
        if cmd.edits() {
            g.last_repeat = Some(RepeatOp::Cmd(cmd));
        }
        // Commands that need the editor: the clipboard and kill ring,
        // prompts, Scheme, other buffers.
        if cmd == Repeat
            && let Some(RepeatOp::Cmd(repeat)) = g.last_repeat
        {
            return self.grid_command(repeat, cx);
        }
        match cmd {
            EditPopup => return self.grid_cell_popup_open(cx),
            SelectMatching => return self.grid_select_matching_prompt(cx),
            Cut => {
                self.grid_copy_selection(cx);
                self.grid_command(Clear, cx);
                if let Some(g) = self.active.grid.as_deref_mut() {
                    g.deselect();
                }
                return self.grid_after(cx);
            }
            Yank => {
                self.grid_copy_selection(cx);
                if let Some(g) = self.active.grid.as_deref_mut() {
                    g.deselect();
                }
                return self.grid_after(cx);
            }
            Paste => return self.grid_paste(PasteMode::All, cx),
            PasteValues => return self.grid_paste(PasteMode::Values, cx),
            PasteFormats => return self.grid_paste(PasteMode::Formats, cx),
            PasteTranspose => return self.grid_paste(PasteMode::Transpose, cx),
            FormulasToValues => return self.grid_formulas_to_values(cx),
            YankPop => return self.grid_yank_pop(cx),
            SortAscending | SortDescending if flag => {
                // `C-u C-c C-s`: ask how to compare (org-table's `C-c ^`).
                self.publish_point();
                self.script.dispatch("(grid-sort-prompt)", false);
                return;
            }
            Goto => {
                let (r, c) = g.view.cursor;
                let here = cell_name(r, c);
                self.open_minibuffer("Go to cell: ", MinibufferPurpose::GridGoto, &here, cx);
                return self.grid_after(cx);
            }
            SearchForward => {
                self.open_minibuffer(
                    "Search cells: ",
                    MinibufferPurpose::GridSearch(Direction::Forward),
                    "",
                    cx,
                );
                return;
            }
            SearchBackward => {
                self.open_minibuffer(
                    "Search cells backward: ",
                    MinibufferPurpose::GridSearch(Direction::Backward),
                    "",
                    cx,
                );
                return;
            }
            SearchNext | SearchPrevious => {
                let Some(pat) = g.search.clone() else {
                    return self.echo("No previous search", cx);
                };
                return self.grid_search(&pat, cmd == SearchNext, cx);
            }
            ViewAsText => return self.grid_view_as_text(cx),
            ExchangeAnchor => return self.grid_exchange_anchor(cx),
            Recenter => return self.grid_recenter(cx),
            JumpToColumn => return self.grid_jump_to_column(cx),
            KillToRowEnd => return self.grid_kill_to_row_end(cx),
            Upcase => return self.grid_change_case(super::ops::CaseOp::Upper, cx),
            Downcase => return self.grid_change_case(super::ops::CaseOp::Lower, cx),
            Capitalize => {
                return self.grid_change_case(super::ops::CaseOp::Capitalize, cx);
            }
            CopyDown => return self.grid_copy_down(flag, cx),
            FillDown => return self.grid_fill(Axis::Rows, cx),
            FillRight => return self.grid_fill(Axis::Cols, cx),
            FillSelection => return self.grid_fill_selection(cx),
            CompleteCell => return self.grid_complete_cell(cx),
            MoveLine(d) => {
                return match d.axis() {
                    Axis::Rows => self.grid_move_rows(d.forward(), cx),
                    Axis::Cols => self.grid_move_columns(d.forward(), cx),
                };
            }
            HideColumn => return self.grid_hide_columns(cx),
            ToggleBold | CycleTextColor | CycleFillColor | ToggleWrap | ClearFormat
            | FormatGeneral | FormatNumber | FormatCurrency | FormatPercent | FormatDate
            | FormatText | IncreaseDecimals | DecreaseDecimals => {
                return self.grid_format(cmd, None, cx);
            }
            ShowColumns => return self.grid_show_columns(cx),
            NarrowToSelection => return self.grid_narrow_to_selection(cx),
            Filter => return self.grid_filter_prompt(cx),
            FilterByValue => return self.grid_filter_by_value(cx),
            Widen => return self.grid_widen(cx),
            CopyAsOrg | CopyAsMarkdown | CopyAsJson => return self.grid_copy_as(cmd, cx),
            TracePrecedents | TraceDependents => {
                return self.grid_trace(cmd == TracePrecedents, cx);
            }
            _ => {}
        }
        // The rest only touch the grid.
        let char_w = self
            .grid_ui
            .geom
            .get(&self.selected_pane)
            .map_or(7.0, |geo| {
                geo.char_w as f64 / f64::from(g.view.zoom).max(0.1)
            });
        let env = CmdEnv {
            count,
            flag,
            char_w,
            max_fit: self.grid_ui.opts.max_autofit_width,
        };
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        match g.apply(cmd, &env) {
            Ok(out) => {
                if let Some(msg) = out.msg {
                    self.echo(msg, cx);
                }
                if out.persist_view {
                    self.grid_persist_view();
                }
            }
            Err(refused) => return self.echo(refused, cx),
        }
        self.grid_after(cx);
    }

    /// `(grid-goto-address "B2:D9")` / the `grid-goto` prompt.
    pub(in crate::editor) fn grid_goto_address(&mut self, addr: &str, cx: &mut Context<Self>) {
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        match parse_address(addr) {
            Some((a, b)) => {
                g.deselect();
                match b {
                    Some(b) => {
                        g.move_to(a.0, a.1, false);
                        g.view.anchor = Some(a);
                        g.view.sel_kind = SelKind::Cells;
                        g.sticky_sel = true;
                        g.move_to(b.0, b.1, true);
                    }
                    None => g.move_to(a.0, a.1, false),
                }
                self.grid_after(cx);
            }
            None => self.echo(format!("Not a cell address: {addr}"), cx),
        }
    }

    /// Ex commands with a grid meaning. `:12` goes to row 12 and `:$` to the
    /// last row. `:C7` / `:B2:D9` jump to or select cells; the column letters
    /// must be upper case, so `:b2` still means buffer 2. Line commands
    /// (`:%s`, `:g`, `:d`, …) are refused with a pointer to the raw view.
    /// Returns whether the command was handled here.
    pub(in crate::editor) fn grid_ex(&mut self, cmd: &str, cx: &mut Context<Self>) -> bool {
        if !self.grid_active() || cmd.is_empty() {
            return false;
        }
        let Some(g) = self.active.grid.as_deref_mut() else {
            return false;
        };
        let col = g.view.cursor.1;
        if cmd.bytes().all(|b| b.is_ascii_digit()) {
            let row = cmd.parse::<usize>().unwrap_or(1).saturating_sub(1);
            g.deselect();
            g.move_to(row, col, false);
            self.grid_after(cx);
            return true;
        }
        if cmd == "$" {
            let last = g.wb.used_rows(SHEET).saturating_sub(1);
            g.deselect();
            g.move_to(last, col, false);
            self.grid_after(cx);
            return true;
        }
        let upper_letters = cmd.split(':').all(|part| {
            part.chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .all(|c| c.is_ascii_uppercase())
        });
        if upper_letters && parse_address(cmd).is_some() {
            self.grid_goto_address(cmd, cx);
            return true;
        }
        let parsed = super::super::ex::parse_ex_line(cmd);
        if matches!(parsed.name.as_str(), "s" | "substitute") {
            self.grid_ex_substitute(&parsed, cmd, cx);
            return true;
        }
        const LINE_COMMANDS: &[&str] = &[
            "s",
            "substitute",
            "&",
            "&&",
            "g",
            "global",
            "v",
            "vglobal",
            "norm",
            "normal",
            "d",
            "delete",
            "m",
            "move",
            "t",
            "co",
            "copy",
            "j",
            "join",
            "sort",
            "y",
            "yank",
            ">",
            "<",
        ];
        if parsed.range.is_some() || LINE_COMMANDS.contains(&parsed.name.as_str()) {
            self.echo(
                format!(
                    ":{cmd} works on text lines, not grid cells — g r / C-c C-t shows the raw text"
                ),
                cx,
            );
            return true;
        }
        false
    }

    /// Find the next (or previous) cell matching `pat` (a regex; smart case)
    /// in reading order from the cursor, wrapping around the data.
    pub(in crate::editor) fn grid_search(
        &mut self,
        pat: &str,
        forward: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        g.search = Some(pat.to_string());
        let smart = super::ops::smart_case(pat);
        let re = match regex::Regex::new(&format!("{smart}{pat}")) {
            Ok(re) => re,
            Err(e) => {
                self.echo(format!("Bad pattern: {e}"), cx);
                return;
            }
        };
        let (rows, cols) = g.used();
        let total = rows.saturating_mul(cols);
        if total == 0 {
            self.echo("No data", cx);
            return;
        }
        let (r, c) = g.view.cursor;
        let here = (r.min(rows - 1)) * cols + c.min(cols - 1);
        for step in 1..=total {
            let i = if forward {
                (here + step) % total
            } else {
                (here + total - step % total) % total
            };
            let (rr, cc) = (i / cols, i % cols);
            if g.row_shown(rr) && g.view.cols.shown(cc) && re.is_match(g.cell(rr, cc)) {
                g.move_to(rr, cc, false);
                if step >= total || (forward && i <= here) || (!forward && i >= here) {
                    self.echo("Search wrapped", cx);
                }
                self.grid_after(cx);
                return;
            }
        }
        self.echo(format!("No cell matches {pat}"), cx);
    }
}
