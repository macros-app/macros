//! Grid inline cell editing, clipboard, keyboard dispatch, and mouse interaction.

use std::time::Duration;

use gpui::{Context, Keystroke, MouseButton, Pixels, Point};

use super::super::input::Handled;
use super::super::*;
use super::*;
use sheets::formula::refs::Axis;
use sheets::grid::cmd::{GridCmd, GridInvocation};
use sheets::grid::scrollbar::BarHit;
use sheets::grid::view::{self, CellEdit, Pos, SelKind, Spread};

impl Editor {
    // --- Cell editing ------------------------------------------------------------

    /// Commit the open cell edit, then move by `(dr, dc)`.
    pub(in crate::editor) fn grid_commit_edit(
        &mut self,
        dr: isize,
        dc: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        let Some(edit) = g.view.edit.take() else {
            return;
        };
        // With helix's extra cursors, every cursor's cell (one undo step).
        let writes = g.commit_writes(&edit);
        if !writes.is_empty() {
            g.set_cells_tracked(&writes);
            g.last_repeat = Some(RepeatOp::SetText(edit.text.clone()));
        }
        g.move_after_commit(&edit, dr, dc);
        self.grid_after(cx);
    }

    /// Whether the active grid has more than one cell selected.
    fn grid_has_range(&self) -> bool {
        self.active
            .grid
            .as_deref()
            .is_some_and(|g| g.view.anchor.is_some() && !g.selection().is_single())
    }

    pub(in crate::editor) fn grid_cancel_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(g) = self.active.grid.as_deref_mut() {
            g.view.edit = None;
        }
        self.grid_after(cx);
    }

    /// Typed text while editing a cell.
    pub(in crate::editor) fn grid_edit_input(&mut self, text: &str, cx: &mut Context<Self>) {
        self.grid_caret_edit(|e| e.insert(text), cx);
    }

    /// The text selected in the cell being edited, if any.
    pub(super) fn grid_edit_selection(&self) -> Option<String> {
        let e = self.active.grid.as_ref()?.view.edit.as_ref()?;
        e.selected_text().map(str::to_string)
    }

    /// Apply `f` to the cell being edited. A caret edit ends any reference
    /// pointing.
    pub(in crate::editor) fn grid_caret_edit(
        &mut self,
        f: impl FnOnce(&mut CellEdit),
        cx: &mut Context<Self>,
    ) {
        if let Some(e) = self
            .active
            .grid
            .as_deref_mut()
            .and_then(|g| g.view.edit.as_mut())
        {
            e.point = None;
            f(e);
        }
        self.grid_after(cx);
    }

    /// Text arriving through the platform input handler (IME commits, and
    /// plain typing that wasn't already taken by [`Self::key_grid`]). Returns
    /// whether the grid consumed it.
    pub(in crate::editor) fn grid_type_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.grid_active() || !self.pending_keys.is_empty() {
            return self.grid_active();
        }
        if self.grid_editing() {
            self.grid_edit_input(text, cx);
        } else if !self.evil_intercepts() && !text.is_empty() {
            self.grid_begin_typing(text, cx);
        }
        true
    }

    /// Spreadsheet-style typing over a cell: replace its contents with `text`.
    fn grid_begin_typing(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        if g.loading.is_some() {
            self.echo("Still loading — editing is available once it finishes", cx);
            return;
        }
        let (r, c) = g.view.cursor;
        let original = g.source(r, c).to_string();
        // The selection stays (as in Excel) for `C-RET` to fill; a plain
        // commit drops it.
        g.view.edit = Some(CellEdit::new(r, c, &original, text.to_string(), true));
        g.view.spread = Spread::Replace;
        g.view.reveal_cursor();
        self.grid_after(cx);
    }

    /// Commit a pending edit (saves call this so a value on screen is never
    /// left out of the file).
    pub(in crate::editor) fn grid_commit_pending(&mut self, cx: &mut Context<Self>) {
        if self.grid_editing() {
            self.grid_commit_edit(0, 0, cx);
        }
    }

    // --- Clipboard ---------------------------------------------------------------

    pub(in crate::editor) fn grid_copy_selection(&mut self, cx: &mut Context<Self>) {
        let Some(g) = self.active.grid.as_deref() else {
            return;
        };
        let sel = g.selection();
        // Under a filter only the rows on screen are copied.
        let block = g.visible_block(&sel);
        let n = block.len() * sel.cols();
        // A single cell copies as its bare text (no trailing newline), which
        // is what pasting into any other app expects.
        let text = if n == 1 {
            block[0][0].clone()
        } else {
            view::to_tsv_block(&block)
        };
        // The clipboard gets values (what other apps expect); remember the
        // formulas so a paste back into a grid pastes those instead.
        self.grid_ui.formula_clip = g.grid_clip(&sel, &text);
        self.set_clipboard(&text, cx);
        self.kill_append = false;
        self.push_kill(text);
        self.echo(
            if n == 1 {
                "Copied 1 cell".to_string()
            } else {
                format!("Copied {n} cells")
            },
            cx,
        );
    }

    /// Paste `text` (the newest kill, or one `M-y` reached) over the
    /// selection. A grid copy's own text pastes what `mode` takes from it.
    pub(in crate::editor) fn grid_paste_text(
        &mut self,
        text: &str,
        mode: PasteMode,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        let clip = self
            .grid_ui
            .formula_clip
            .as_ref()
            .filter(|c| c.text == text);
        // (A copied formula whose result is "" copies as empty text.)
        if text.is_empty() && clip.is_none() {
            self.echo("Clipboard is empty", cx);
            return;
        }
        if mode == PasteMode::Formats && clip.is_none() {
            self.echo("No formats to paste: the kill isn't a grid copy", cx);
            return;
        }
        let block = view::parse_clipboard_block(text, g.wb.dialect().delimiter);
        let mut block = if block.is_empty() {
            vec![vec![String::new()]]
        } else {
            block
        };
        let transpose = mode == PasteMode::Transpose;
        if transpose {
            let w = block.iter().map(Vec::len).max().unwrap_or(0);
            block = (0..w)
                .map(|c| {
                    block
                        .iter()
                        .map(|row| row.get(c).cloned().unwrap_or_default())
                        .collect()
                })
                .collect();
        }
        // A block position of the copy, where it lands in `block`.
        let place = |bi: usize, bc: usize| if transpose { (bc, bi) } else { (bi, bc) };
        let sel = g.selection();
        let single = block.len() == 1 && block[0].len() == 1;
        // `(row, col, block row, block col)` of every cell the paste writes.
        let mut targets = Vec::new();
        if single && !sel.is_single() {
            // One value pasted over a range fills the range (Excel) — the
            // cells shown, not the rows a filter hides.
            let rows = g.used().0;
            for r in sel.r0..=sel.r1 {
                if r < rows && !g.row_shown(r) {
                    continue;
                }
                for c in (sel.c0..=sel.c1).filter(|&c| g.view.cols.shown(c)) {
                    targets.push((r, c, 0, 0));
                }
            }
        } else {
            for (dr, row) in block.iter().enumerate() {
                for dc in 0..row.len() {
                    targets.push((sel.r0 + dr, sel.c0 + dc, dr, dc));
                }
            }
        }
        let n = targets.len();
        if mode == PasteMode::Formats {
            let mut fmts = HashMap::new();
            for (bi, bc, f) in clip.map(|c| c.formats.as_slice()).unwrap_or_default() {
                fmts.insert(place(*bi, *bc), *f);
            }
            g.set_formats(
                targets.iter().map(|&(r, c, bi, bc)| {
                    ((r, c), fmts.get(&(bi, bc)).copied().unwrap_or_default())
                }),
            );
        } else {
            let mut edits: Vec<(usize, usize, String)> = targets
                .iter()
                .map(|&(r, c, bi, bc)| {
                    let v = &block[bi][bc];
                    // Values never become formulas: `=…` text stays text.
                    let v = if mode == PasteMode::Values && v.len() > 1 && v.starts_with('=') {
                        format!("'{v}")
                    } else {
                        v.clone()
                    };
                    (r, c, v)
                })
                .collect();
            // A grid copy pastes its formulas, references moved by the paste
            // offset (Excel's paste) — or, as values, the exact results; other
            // text pastes as typed.
            if let Some(clip) = clip {
                let at: HashMap<Pos, usize> = (clip.cells.iter().enumerate())
                    .map(|(i, (bi, bc, ..))| (place(*bi, *bc), i))
                    .collect();
                for (&(_, _, bi, bc), e) in targets.iter().zip(edits.iter_mut()) {
                    let Some(&i) = at.get(&(bi, bc)) else {
                        continue;
                    };
                    let (_, _, sr, sc, f) = &clip.cells[i];
                    e.2 = if mode == PasteMode::Values {
                        clip.values[i].clone()
                    } else {
                        super::super::grid_formula::translated(
                            f,
                            e.0 as isize - *sr as isize,
                            e.1 as isize - *sc as isize,
                        )
                    };
                }
            }
            g.set_cells_tracked(&edits);
        }
        if !single {
            let h = block.len();
            let w = block.iter().map(Vec::len).max().unwrap_or(1);
            g.view.cursor = (sel.r0, sel.c0);
            g.view.anchor = Some((sel.r0 + h - 1, sel.c0 + w - 1));
            g.view.sel_kind = SelKind::Cells;
            g.sticky_sel = false;
        }
        let (cmd, what) = match mode {
            PasteMode::All => (GridCmd::Paste, "Pasted"),
            PasteMode::Values => (GridCmd::PasteValues, "Pasted values of"),
            PasteMode::Formats => (GridCmd::PasteFormats, "Pasted formats of"),
            PasteMode::Transpose => (GridCmd::PasteTranspose, "Pasted transposed"),
        };
        g.last_repeat = Some(RepeatOp::Cmd(cmd));
        self.echo(format!("{what} {n} cells"), cx);
        self.grid_after(cx);
    }

    // --- Keys ---------------------------------------------------------------------

    /// Grid key layer (see `dispatch_keystroke`): cell insert first, then the
    /// grid keymaps. Falls through for chords the grid doesn't bind, so the
    /// global maps (`C-x C-s`, `M-x`) still work.
    pub(in crate::editor) fn key_grid(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        if !self.grid_active() || ks.key.is_empty() {
            return Handled::No;
        }
        if self.grid_editing() {
            return self.key_grid_edit(ks, cx);
        }
        // A `C-u` argument being typed: digits extend it; any other key ends
        // it (leaving the count pending for the command this key runs). The
        // universal-argument layer sits after this one, so it must be fed
        // from here.
        if self.uarg.reading && self.handle_prefix_arg(ks, cx) {
            cx.stop_propagation();
            return Handled::Yes;
        }
        let chord = chord_string(ks);
        let modal = self.evil_intercepts();
        // Vim count prefix (`5G`, `3j`).
        if modal
            && self.pending_keys.is_empty()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
            && let Some(d) = chord.parse::<usize>().ok().filter(|&d| d < 10)
            && (d != 0 || self.modal_count.is_some())
        {
            let n = self.modal_count.unwrap_or(0).saturating_mul(10) + d;
            self.modal_count = Some(n.min(1_000_000_000));
            self.status = format!("{n}").into();
            cx.notify();
            cx.stop_propagation();
            return Handled::Yes;
        }
        let pending = self.pending_keys.join(" ");
        let sequence = if pending.is_empty() {
            chord.clone()
        } else {
            format!("{pending} {chord}")
        };
        match self.grid_resolve(&sequence) {
            GridKey::Bound(expr) => {
                self.pending_keys.clear();
                if self.grid_ui.echo.as_ref() != Some(&self.status) {
                    self.status = SharedString::default();
                }
                self.grid_run(&expr, cx);
                cx.stop_propagation();
                Handled::Yes
            }
            GridKey::Prefix => {
                self.pending_keys.push(chord);
                self.status = format!("{}-", pretty_sequence(&sequence)).into();
                cx.notify();
                cx.stop_propagation();
                Handled::Yes
            }
            GridKey::Miss => {
                // A modal leader sequence (`SPC f f`): the leader layer's.
                if modal
                    && !ks.modifiers.platform
                    && !matches!(
                        self.keymap.resolve_leader(None, &sequence),
                        crate::mode::LeaderMatch::Miss
                    )
                {
                    return Handled::No;
                }
                // The global maps know this sequence (`C-x C-s` after the
                // grid's own `C-x g` made `C-x` a shared prefix): theirs.
                if self.keymap.resolve(&self.active.modes, &sequence).is_some()
                    || self.keymap.is_prefix(&self.active.modes, &sequence)
                {
                    return Handled::No;
                }
                let ours = !pending.is_empty() && self.grid_is_prefix(&pending);
                let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
                if ours || (pending.is_empty() && plain) {
                    // A dead grid sequence, or an unbound plain key: under
                    // Emacs bindings a printable key starts editing the cell
                    // (spreadsheet typing); under evil/helix it's swallowed.
                    self.pending_keys.clear();
                    self.modal_count = None;
                    if !modal && pending.is_empty() && plain {
                        if let Some(text) = ks.key_char.clone().filter(|t| !t.is_empty()) {
                            self.grid_begin_typing(&text, cx);
                        }
                    } else if ours {
                        self.status = format!("{} is undefined", pretty_sequence(&sequence)).into();
                    }
                    cx.notify();
                    cx.stop_propagation();
                    return Handled::Yes;
                }
                // A Ctrl/Alt chord or someone else's prefix: let the global
                // maps have it.
                Handled::No
            }
        }
    }

    /// Resolve against the active modal overlay, then the base `grid-mode` map.
    fn grid_resolve(&self, sequence: &str) -> GridKey {
        let overlay = self
            .evil_intercepts()
            .then(|| format!("{}:grid-mode", self.modal_collection_prefix()));
        if let Some(km) = overlay.as_deref() {
            if let Some(expr) = self.keymap.resolve_mode(km, sequence) {
                return GridKey::Bound(expr.to_string());
            }
            if self.keymap.is_prefix_mode(km, sequence) {
                return GridKey::Prefix;
            }
        }
        if let Some(expr) = self.keymap.resolve_mode("grid-mode", sequence) {
            return GridKey::Bound(expr.to_string());
        }
        if self.keymap.is_prefix_mode("grid-mode", sequence) {
            return GridKey::Prefix;
        }
        GridKey::Miss
    }

    fn grid_is_prefix(&self, sequence: &str) -> bool {
        matches!(self.grid_resolve(sequence), GridKey::Prefix)
    }

    /// Run a bound grid expression under the pending count.
    fn grid_run(&mut self, expr: &str, cx: &mut Context<Self>) {
        let count = self.modal_count.take().unwrap_or(0);
        let name = expr
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .split(char::is_whitespace)
            .next()
            .unwrap_or("")
            .to_string();
        let grid_cmd = GridCmd::from_name(&name);
        self.record_event(MacroEvent::Command(expr.to_string()));
        // An Emacs `C-u N` prefix: a flag for some commands, else a count.
        let prefix = self.uarg.pending.take();
        match grid_cmd {
            // Through the command router, so commands it handles itself
            // (`grid-toggle-view`, popup commit) work from keys too.
            Some(cmd) => {
                let mut inv = GridInvocation {
                    count,
                    ..cmd.into()
                };
                match prefix {
                    Some(_) if cmd.prefix_is_flag() => inv.flag = true,
                    Some(n) if count == 0 && n > 1 => inv.count = n as usize,
                    _ => {}
                }
                self.apply_command(EditorCommand::Grid(inv), cx);
            }
            None => {
                let count = match prefix {
                    Some(n) if count == 0 => n.max(1) as usize,
                    _ => count,
                };
                for _ in 0..count.clamp(1, 10_000) {
                    self.run_script(expr, cx);
                }
            }
        }
    }

    /// Keys while a cell is being edited.
    fn key_grid_edit(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if !self.pending_keys.is_empty() {
            return Handled::No; // finishing a global prefix (C-x C-s)
        }
        let chord = chord_string(ks);
        if let Some((dr, extend)) = match chord.as_str() {
            "shift-up" => Some((-1, true)),
            "shift-down" => Some((1, true)),
            _ => None,
        } && self.grid_point(dr, 0, extend, cx)
        {
            cx.stop_propagation();
            return Handled::Yes;
        }
        if self.grid_completion_open() {
            match chord.as_str() {
                "escape" | "ctrl-g" => {
                    self.grid_completion_dismiss(cx);
                    cx.stop_propagation();
                    return Handled::Yes;
                }
                "ctrl-n" | "ctrl-p" => {
                    self.grid_completion_move(if chord == "ctrl-n" { 1 } else { -1 }, cx);
                    cx.stop_propagation();
                    return Handled::Yes;
                }
                _ => {}
            }
        }
        match chord.as_str() {
            "escape" => self.grid_commit_edit(0, 0, cx),
            "ctrl-g" => self.grid_cancel_edit(cx),
            "shift-enter" => self.grid_commit_edit(-1, 0, cx),
            "shift-tab" => self.grid_commit_edit(0, -1, cx),
            // Excel's Ctrl+Enter: with a range selected, the entry goes into
            // every selected cell; on one cell it's a line break.
            "ctrl-enter" if self.grid_has_range() => {
                if let Some(g) = self.active.grid.as_deref_mut() {
                    g.last_repeat = Some(RepeatOp::Cmd(GridCmd::FillSelection));
                }
                self.grid_fill_selection(cx);
            }
            "alt-enter" | "ctrl-enter" | "ctrl-j" => self.grid_edit_input("\n", cx),
            "ctrl-a" => self.grid_caret_edit(CellEdit::home, cx),
            "ctrl-e" => self.grid_caret_edit(CellEdit::end, cx),
            "ctrl-f" => self.grid_caret_edit(CellEdit::right, cx),
            "ctrl-b" => self.grid_caret_edit(CellEdit::left, cx),
            "alt-f" | "alt-right" => self.grid_caret_edit(CellEdit::word_right, cx),
            "alt-b" | "alt-left" => self.grid_caret_edit(CellEdit::word_left, cx),
            "ctrl-w" | "alt-backspace" => self.grid_caret_edit(CellEdit::kill_word_back, cx),
            "ctrl-u" => self.grid_caret_edit(CellEdit::kill_to_start, cx),
            "ctrl-k" => self.grid_caret_edit(CellEdit::kill_to_end, cx),
            "ctrl-d" => self.grid_caret_edit(CellEdit::delete, cx),
            "ctrl-h" => self.grid_caret_edit(CellEdit::backspace, cx),
            // Emacs `completion-at-point`: finish the value from the column.
            "alt-tab" | "ctrl-alt-i" | "alt-/" => self.grid_complete_cell(cx),
            _ => {
                let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
                match ks.key_char.clone().filter(|t| plain && !t.is_empty()) {
                    Some(text) => self.grid_edit_input(&text, cx),
                    None => return Handled::No, // C-x, M-x, cmd-v, … go global
                }
            }
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// OS-special keys (bound as gpui actions, so they never reach
    /// `on_key_down`) on a grid. Returns whether the grid took the key.
    pub(in crate::editor) fn grid_action_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.grid_active() {
            return false;
        }
        if self.grid_editing() {
            // The function-name dropdown takes the arrows, Tab and Enter.
            if self.grid_completion_open() {
                match key {
                    "up" => {
                        return {
                            self.grid_completion_move(-1, cx);
                            true
                        };
                    }
                    "down" => {
                        return {
                            self.grid_completion_move(1, cx);
                            true
                        };
                    }
                    "tab" | "enter" if self.grid_complete_function(None, cx) => return true,
                    _ => {}
                }
            }
            let point = match key {
                "up" => Some((-1, 0, false)),
                "down" => Some((1, 0, false)),
                "left" => Some((0, -1, false)),
                "right" => Some((0, 1, false)),
                "shift-left" => Some((0, -1, true)),
                "shift-right" => Some((0, 1, true)),
                _ => None,
            };
            if let Some((dr, dc, extend)) = point
                && self.grid_point(dr, dc, extend, cx)
            {
                return true;
            }
            match key {
                "enter" => self.grid_commit_edit(1, 0, cx),
                "tab" => self.grid_commit_edit(0, 1, cx),
                "up" => self.grid_commit_edit(-1, 0, cx),
                "down" => self.grid_commit_edit(1, 0, cx),
                "left" => self.grid_caret_edit(CellEdit::left, cx),
                "right" => self.grid_caret_edit(CellEdit::right, cx),
                "home" => self.grid_caret_edit(CellEdit::home, cx),
                "end" => self.grid_caret_edit(CellEdit::end, cx),
                "shift-left" => self.grid_caret_edit(|e| e.select_with(CellEdit::left), cx),
                "shift-right" => self.grid_caret_edit(|e| e.select_with(CellEdit::right), cx),
                "shift-home" => self.grid_caret_edit(|e| e.select_with(CellEdit::home), cx),
                "shift-end" => self.grid_caret_edit(|e| e.select_with(CellEdit::end), cx),
                "backspace" => self.grid_caret_edit(CellEdit::backspace, cx),
                "delete" => self.grid_caret_edit(CellEdit::delete, cx),
                _ => {}
            }
            return true;
        }
        // `C-u 5 ↓`: the argument ends here (see `key_grid`).
        if self.uarg.reading {
            self.uarg.pending = Some(super::prefix_arg_value(self.uarg.digits, self.uarg.cu));
            self.reset_uarg();
        }
        let pending = self.pending_keys.join(" ");
        let sequence = if pending.is_empty() {
            key.to_string()
        } else {
            format!("{pending} {key}")
        };
        match self.grid_resolve(&sequence) {
            GridKey::Bound(expr) => {
                self.pending_keys.clear();
                self.grid_run(&expr, cx);
            }
            GridKey::Prefix => {
                self.pending_keys.push(key.to_string());
                cx.notify();
            }
            GridKey::Miss => {
                self.pending_keys.clear();
                self.modal_count = None;
            }
        }
        true
    }

    // --- Mouse ---------------------------------------------------------------------

    fn grid_hit(&self, pane: usize, pos: Point<Pixels>) -> Option<GridHit> {
        let geo = self.grid_ui.geom.get(&pane)?;
        let g = self.pane_grid(pane)?;
        let x = f32::from(pos.x) - f32::from(geo.origin.x);
        let y = f32::from(pos.y) - f32::from(geo.origin.y);
        if y < geo.bar_h {
            return Some(if x < NAME_BOX_WIDTH {
                GridHit::NameBox
            } else {
                GridHit::Bar { x }
            });
        }
        let (cx0, cy0) = (geo.header_w, geo.bar_h + geo.header_h);
        let v = &g.view;
        if y < cy0 {
            if x < cx0 {
                return Some(GridHit::Corner);
            }
            let cxr = (x - cx0) as f64;
            let col = v.col_at(cxr);
            let right = v.col_x(col) + v.col_px(col);
            let left = v.col_x(col);
            if (cxr - right).abs() <= BORDER_GRAB as f64 {
                return Some(GridHit::ColBorder(col));
            }
            if col > 0 && left >= 1.0 && (cxr - left).abs() <= BORDER_GRAB as f64 {
                // The left border of `col` is the right border of the
                // previous visible column — when there is one on screen (a
                // hidden first column has no border to grab).
                let prev = v.col_at(left - 1.0);
                if prev != col {
                    return Some(GridHit::ColBorder(prev));
                }
            }
            return Some(GridHit::ColHeader(col));
        }
        let cyr = (y - cy0) as f64;
        let row = v.row_at(cyr);
        if x < cx0 {
            let bottom = v.row_y(row) + v.row_px(row);
            let top = v.row_y(row);
            if (cyr - bottom).abs() <= BORDER_GRAB as f64 {
                return Some(GridHit::RowBorder(row));
            }
            if row > 0 && top >= 1.0 && (cyr - top).abs() <= BORDER_GRAB as f64 {
                let prev = v.row_at(top - 1.0);
                if prev != row {
                    return Some(GridHit::RowBorder(prev));
                }
            }
            return Some(GridHit::RowHeader(row));
        }
        Some(GridHit::Cell(row, v.col_at((x - cx0) as f64)))
    }

    /// A mouse press on a grid pane. Returns whether a grid took it.
    pub(in crate::editor) fn grid_mouse_down(
        &mut self,
        pos: Point<Pixels>,
        button: MouseButton,
        clicks: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if button != MouseButton::Left {
            return false;
        }
        // A click on the function-name dropdown picks that name.
        if self.grid_completion_open()
            && let Some(hit) = self.grid_ui.completion_hit
            && hit.bounds.contains(&pos)
        {
            let row = ((pos.y - hit.bounds.origin.y) / hit.row_height) as usize;
            if row < hit.rows {
                self.grid_complete_function(Some(hit.start + row), cx);
            }
            return true;
        }
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        if self.pane_grid(pane).is_none() {
            return false;
        }
        if pane != self.selected_pane {
            self.select_pane(pane, cx);
        }
        if self.grid_bar_down(pane, pos, cx) {
            return true;
        }
        let Some(hit) = self.grid_hit(pane, pos) else {
            return true;
        };
        // A click anywhere but the open cell/bar commits the edit first.
        // Typing a formula after an operator: a click points at the cell,
        // inserting its reference (Excel's point mode).
        if let GridHit::Cell(r, c) = hit
            && let Some(e) = self
                .active
                .grid
                .as_deref_mut()
                .and_then(|g| g.view.edit.as_mut())
            && (e.row, e.col) != (r, c)
            && e.point_eligible()
        {
            let anchor = if shift {
                e.point.as_ref().map_or((r, c), |p| p.anchor)
            } else {
                (r, c)
            };
            e.set_point(anchor, (r, c));
            self.grid_after(cx);
            return true;
        }
        let keep_edit = matches!(hit, GridHit::Bar { .. })
            || matches!(hit, GridHit::Cell(r, c)
                if self.active.grid.as_ref().and_then(|g| g.view.edit.as_ref())
                    .is_some_and(|e| e.row == r && e.col == c));
        if !keep_edit {
            self.grid_commit_pending(cx);
        }
        let geo = self.grid_ui.geom.get(&pane).copied();
        let Some(g) = self.active.grid.as_deref_mut() else {
            return true;
        };
        let (rows, cols) = g.used();
        // A click elsewhere is a new selection: helix's extra cursors go.
        if !keep_edit && !matches!(hit, GridHit::ColBorder(_) | GridHit::RowBorder(_)) {
            g.view.cursors.clear();
        }
        match hit {
            GridHit::NameBox => {
                self.grid_command(GridCmd::Goto, cx);
                return true;
            }
            GridHit::Bar { x } => {
                if g.view.edit.is_none() && g.loading.is_none() {
                    let (r, c) = g.view.cursor;
                    let text = g.source(r, c).to_string();
                    g.view.edit = Some(CellEdit::new(r, c, &text, text.clone(), true));
                    g.view.spread = Spread::Append;
                }
                if let (Some(e), Some(geo)) = (g.view.edit.as_mut(), geo) {
                    e.in_bar = true;
                    let at = geo.bar_char_at(x);
                    match clicks {
                        // Triple-click: everything (to copy, or Backspace
                        // to clear); double-click: the word.
                        3.. => e.select_all(),
                        2 => e.select_word_at(at),
                        _ => {
                            if shift {
                                e.extend_to_chars(at);
                            } else {
                                e.set_caret_chars(at);
                            }
                            self.grid_ui.drag = Some(GridDrag::BarText { pane, x });
                        }
                    }
                }
            }
            GridHit::Corner => {
                g.view.anchor = Some((0, 0));
                g.view.cursor = (rows.saturating_sub(1), cols.saturating_sub(1));
                g.view.sel_kind = SelKind::Cells;
            }
            GridHit::ColBorder(col) | GridHit::RowBorder(col) => {
                let is_col = matches!(hit, GridHit::ColBorder(_));
                if clicks >= 2 && is_col {
                    // Double-click a column border: auto-fit (every selected
                    // column when the border belongs to the selection).
                    let char_w = geo.map_or(7.0, |geo| {
                        geo.char_w as f64 / f64::from(g.view.zoom).max(0.1)
                    });
                    let top = g.view.top_row();
                    let page = g.view.page_rows();
                    for c in selected_or(g, col, Axis::Cols) {
                        let sample = (0..rows.min(AUTOFIT_SAMPLE))
                            .chain((top..top + page + 1).filter(|&x| x < rows));
                        let w = g.fit_width(c, sample, char_w, self.grid_ui.opts.max_autofit_width);
                        g.resize(Axis::Cols, c, w);
                    }
                    self.grid_persist_view();
                } else {
                    let (start, size) = if is_col {
                        (g.view.col_x(col) as f32, g.view.cols.size(col))
                    } else {
                        (g.view.row_y(col) as f32, g.view.rows.size(col))
                    };
                    self.grid_ui.drag = Some(GridDrag::Resize {
                        pane,
                        axis: if is_col { Axis::Cols } else { Axis::Rows },
                        idx: col,
                        start,
                        size,
                    });
                }
            }
            GridHit::ColHeader(col) => {
                if shift && g.view.anchor.is_some() && g.view.sel_kind == SelKind::Cols {
                    g.view.cursor.1 = col;
                } else {
                    g.view.anchor = Some((0, col));
                    g.view.cursor = (g.view.cursor.0, col);
                    g.view.sel_kind = SelKind::Cols;
                }
                g.sticky_sel = false;
                self.grid_ui.drag = Some(GridDrag::Select { pane });
            }
            GridHit::RowHeader(row) => {
                if shift && g.view.anchor.is_some() && g.view.sel_kind == SelKind::Rows {
                    g.view.cursor.0 = row;
                } else {
                    g.view.anchor = Some((row, 0));
                    g.view.cursor = (row, g.view.cursor.1);
                    g.view.sel_kind = SelKind::Rows;
                }
                g.sticky_sel = false;
                self.grid_ui.drag = Some(GridDrag::Select { pane });
            }
            GridHit::Cell(r, c) => {
                if keep_edit {
                    let col_x = g.view.col_x(c) as f32;
                    if let (Some(e), Some(geo)) = (g.view.edit.as_mut(), geo) {
                        e.in_bar = false;
                        let x0 = geo.header_w + col_x;
                        let rel = f32::from(pos.x) - f32::from(geo.origin.x) - x0 - 3.0;
                        e.set_caret_chars((rel.max(0.0) / geo.char_w.max(1.0)).round() as usize);
                    }
                } else if clicks >= 2 && g.loading.is_none() {
                    g.view.anchor = None;
                    g.view.cursor = (r, c);
                    let text = g.source(r, c).to_string();
                    g.view.edit = Some(CellEdit::new(r, c, &text, text.clone(), true));
                } else {
                    if shift {
                        g.view.anchor.get_or_insert(g.view.cursor);
                        g.view.sel_kind = SelKind::Cells;
                    } else {
                        g.view.anchor = Some((r, c));
                        g.view.sel_kind = SelKind::Cells;
                    }
                    g.view.cursor = (r, c);
                    g.sticky_sel = false;
                    self.grid_ui.drag = Some(GridDrag::Select { pane });
                }
            }
        }
        self.grid_after(cx);
        true
    }

    /// A press on a scrollbar: the thumb starts a drag, the track pages
    /// toward the press. Only the view scrolls; the cursor stays put (as
    /// with the wheel), and an open cell edit stays open.
    fn grid_bar_down(&mut self, pane: usize, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some((axis, bar, at)) = self.grid_ui.geom.get(&pane).and_then(|geo| geo.bar_at(pos))
        else {
            return false;
        };
        match bar.hit(at) {
            BarHit::Thumb(grab) => {
                self.grid_ui.drag = Some(GridDrag::Scroll {
                    pane,
                    axis,
                    grab,
                    bar,
                });
            }
            hit => self.grid_set_scroll(pane, axis, bar.page(hit == BarHit::After)),
        }
        cx.notify();
        true
    }

    /// Scroll `pane` along `axis` to `offset` (unzoomed px).
    fn grid_set_scroll(&mut self, pane: usize, axis: Axis, offset: f64) {
        if let Some(g) = self.pane_grid_mut(pane) {
            match axis {
                Axis::Rows => g.view.scroll_y = offset,
                Axis::Cols => g.view.scroll_x = offset,
            }
            g.view.clamp_scroll();
        }
    }

    /// Mouse motion: a grid drag in progress, or the pointer moving over
    /// (or off) a scrollbar. Returns whether a drag took it.
    pub(in crate::editor) fn grid_mouse_move(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.grid_ui.drag else {
            let hover = self.pane_at_position(pos).and_then(|pane| {
                let (axis, ..) = self.grid_ui.geom.get(&pane)?.bar_at(pos)?;
                self.pane_grid(pane).map(|_| (pane, axis))
            });
            if hover != self.grid_ui.bar_hover {
                self.grid_ui.bar_hover = hover;
                cx.notify();
            }
            return false;
        };
        match drag {
            GridDrag::Scroll {
                pane,
                axis,
                grab,
                bar,
            } => {
                let at = match axis {
                    Axis::Rows => f32::from(pos.y),
                    Axis::Cols => f32::from(pos.x),
                };
                self.grid_set_scroll(pane, axis, bar.offset_at(at - grab));
                cx.notify();
            }
            GridDrag::BarText { pane, .. } => {
                let Some(geo) = self.grid_ui.geom.get(&pane).copied() else {
                    return true;
                };
                let x = f32::from(pos.x) - f32::from(geo.origin.x);
                self.grid_ui.drag = Some(GridDrag::BarText { pane, x });
                // Past either end, the char at that end: the timer scrolls on.
                let (lo, hi) = geo.bar_text_span();
                let at = geo.bar_char_at(x.clamp(lo, hi));
                if let Some(e) = self.pane_grid_mut(pane).and_then(|g| g.view.edit.as_mut()) {
                    e.extend_to_chars(at);
                }
                if geo.bar_overshoot(x) != 0.0 && !self.grid_ui.bar_autoscroll {
                    self.grid_ui.bar_autoscroll = true;
                    self.schedule_grid_bar_autoscroll(cx);
                }
                cx.notify();
            }
            GridDrag::Select { pane } => {
                let Some(hit) = self.grid_hit(pane, pos) else {
                    return true;
                };
                let Some(g) = self.pane_grid_mut(pane) else {
                    return true;
                };
                match (hit, g.view.sel_kind) {
                    (GridHit::Cell(r, c), SelKind::Cells) => g.view.cursor = (r, c),
                    (GridHit::Cell(r, _) | GridHit::RowHeader(r), SelKind::Rows) => {
                        g.view.cursor.0 = r
                    }
                    (GridHit::Cell(_, c) | GridHit::ColHeader(c), SelKind::Cols) => {
                        g.view.cursor.1 = c
                    }
                    _ => {}
                }
                self.grid_after(cx);
            }
            GridDrag::Resize {
                pane,
                axis,
                idx,
                start,
                ..
            } => {
                let cols = axis == Axis::Cols;
                let Some(geo) = self.grid_ui.geom.get(&pane).copied() else {
                    return true;
                };
                let zoom = self.pane_grid(pane).map_or(1.0, |g| g.view.zoom).max(0.1);
                let (cx0, cy0) = geo.cells_origin();
                let edge = if cols {
                    f32::from(pos.x) - cx0
                } else {
                    f32::from(pos.y) - cy0
                };
                let size = (((edge - start) / zoom) as f64).max(0.0);
                self.grid_ui.drag = Some(GridDrag::Resize {
                    pane,
                    axis,
                    idx,
                    start,
                    size,
                });
                let px_size = (size * zoom as f64).round();
                let label = if cols {
                    let chars = size / 7.0;
                    format!("Width: {chars:.2} ({px_size} px)")
                } else {
                    format!("Height: {:.2} ({px_size} px)", size * 0.75)
                };
                self.status = label.into();
                cx.notify();
            }
        }
        true
    }

    /// One tick of the formula bar scrolling under a text drag held past its
    /// edge: the selection grows by a few chars toward the pointer (faster
    /// the further past it is), and the bar follows the caret. Stops itself
    /// when the drag ends or the pointer comes back over the text.
    fn schedule_grid_bar_autoscroll(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(Duration::from_millis(30));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |editor, cx| {
                let step = match editor.grid_ui.drag {
                    Some(GridDrag::BarText { pane, x }) => {
                        editor.grid_ui.geom.get(&pane).map(|geo| {
                            (pane, geo.bar_overshoot(x) / (4.0 * geo.bar_char_w.max(1.0)))
                        })
                    }
                    _ => None,
                };
                let Some((pane, over)) = step.filter(|&(_, over)| over != 0.0) else {
                    editor.grid_ui.bar_autoscroll = false;
                    return;
                };
                let n = (over.abs().ceil() as isize).clamp(1, 8) * over.signum() as isize;
                if let Some(e) = editor
                    .pane_grid_mut(pane)
                    .and_then(|g| g.view.edit.as_mut())
                {
                    e.extend_by_chars(n);
                }
                cx.notify();
                editor.schedule_grid_bar_autoscroll(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Mouse release: finish a resize (applied now, as one undo step) or a
    /// scrollbar drag.
    pub(in crate::editor) fn grid_mouse_up(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.grid_ui.drag.take() else {
            return;
        };
        if let GridDrag::Scroll { .. } = drag {
            // The extent is recomputed from the new offset.
            cx.notify();
        }
        if let GridDrag::Resize {
            pane,
            axis,
            idx,
            size,
            ..
        } = drag
        {
            if let Some(g) = self.pane_grid_mut(pane) {
                for i in selected_or(g, idx, axis) {
                    g.resize(axis, i, size);
                }
            }
            self.status = SharedString::default();
            if self.pane_grid(pane).is_some() && self.selected_pane == pane {
                self.grid_persist_view();
            }
            self.grid_after(cx);
        }
    }

    /// The wheel over a grid pane scrolls it (Shift = horizontal; Cmd/Ctrl
    /// zooms). Returns whether a grid took it.
    pub(in crate::editor) fn grid_scroll(
        &mut self,
        pos: Point<Pixels>,
        dx: f32,
        dy: f32,
        zoom: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        let Some(g) = self.pane_grid_mut(pane) else {
            return false;
        };
        if zoom {
            if dy.abs() > 0.5 {
                g.view.step_zoom(if dy > 0.0 { 1 } else { -1 });
            }
        } else {
            let z = f64::from(g.view.zoom).max(0.1);
            let (dx, dy) = if shift && dx.abs() < 0.01 {
                (dy, 0.0)
            } else {
                (dx, dy)
            };
            g.view.scroll_x -= dx as f64 / z;
            g.view.scroll_y -= dy as f64 / z;
            g.view.clamp_scroll();
            self.multiplexer_client_sync_pane_scroll(pane);
        }
        cx.notify();
        true
    }
}

/// Result of resolving a key sequence against the grid keymaps.
enum GridKey {
    Bound(String),
    Prefix,
    Miss,
}

/// Whole rows or whole columns: the selection kind of a line along `axis`.
pub(in crate::editor) fn line_kind(axis: Axis) -> SelKind {
    match axis {
        Axis::Cols => SelKind::Cols,
        Axis::Rows => SelKind::Rows,
    }
}

/// The columns (or rows) a header-border action applies to: every selected
/// one when `idx` is part of a whole-column (row) selection, else just `idx`.
fn selected_or(g: &GridDoc, idx: usize, axis: Axis) -> Vec<usize> {
    if g.view.anchor.is_some() && g.view.sel_kind == line_kind(axis) {
        let (a, b) = g.view.selection((usize::MAX, usize::MAX)).span(axis);
        if (a..=b).contains(&idx) {
            return (a..=b).collect();
        }
    }
    vec![idx]
}
