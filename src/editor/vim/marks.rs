//! Vim marks and jump list methods on [`Editor`].

use gpui::Context;

use super::super::*;
use super::*;

impl Editor {
    // --- marks & jumps ------------------------------------------------------

    /// Keep marks and jump positions in the active buffer aligned with an
    /// edit of `[start, old_end)` → `new_len` bytes (called from every edit
    /// and undo/redo step).
    pub(in crate::editor) fn shift_vim_positions(
        &mut self,
        start: usize,
        old_end: usize,
        new_len: usize,
    ) {
        let name = &self.active.name;
        if let Some(m) = self.vim.marks.get_mut(name) {
            for p in m.values_mut() {
                *p = shift_pos(*p, start, old_end, new_len);
            }
        }
        for g in self.vim.global_marks.values_mut() {
            if &g.buffer == name {
                g.pos = shift_pos(g.pos, start, old_end, new_len);
            }
        }
        for j in self.vim.jumps.iter_mut() {
            if &j.buffer == name {
                j.pos = shift_pos(j.pos, start, old_end, new_len);
            }
        }
        for a in self.vim.ex_anchors.iter_mut() {
            if let Some(p) = *a {
                // A removal covering the line start deletes the line.
                *a = if old_end > start && start <= p && p < old_end {
                    None
                } else {
                    Some(shift_pos(p, start, old_end, new_len))
                };
            }
        }
    }

    /// Marks and jump positions in the active buffer inside `range`, as
    /// offsets from its start — so a block that is cut and re-inserted
    /// elsewhere (`:m`) can bring them along via [`Self::restore_vim_positions`].
    pub(in crate::editor) fn take_vim_positions(&self, range: Range<usize>) -> MovedPositions {
        let name = &self.active.name;
        let inside = |p: usize| range.contains(&p).then(|| p - range.start);
        let mut moved = MovedPositions::default();
        if let Some(m) = self.vim.marks.get(name) {
            for (&c, &p) in m {
                if let Some(off) = inside(p) {
                    moved.local.push((c, off));
                }
            }
        }
        for (&c, g) in &self.vim.global_marks {
            if &g.buffer == name
                && let Some(off) = inside(g.pos)
            {
                moved.global.push((c, off));
            }
        }
        for (i, j) in self.vim.jumps.iter().enumerate() {
            if &j.buffer == name
                && let Some(off) = inside(j.pos)
            {
                moved.jumps.push((i, off));
            }
        }
        moved
    }

    /// Put positions taken by [`Self::take_vim_positions`] back, relative to
    /// the block's new start.
    pub(in crate::editor) fn restore_vim_positions(&mut self, moved: MovedPositions, start: usize) {
        if let Some(m) = self.vim.marks.get_mut(&self.active.name) {
            for (c, off) in moved.local {
                m.insert(c, start + off);
            }
        }
        for (c, off) in moved.global {
            if let Some(g) = self.vim.global_marks.get_mut(&c) {
                g.pos = start + off;
            }
        }
        for (i, off) in moved.jumps {
            if let Some(j) = self.vim.jumps.get_mut(i) {
                j.pos = start + off;
            }
        }
    }

    /// Set an automatic mark in the active buffer (no-op unless evil is on).
    pub(in crate::editor) fn set_auto_mark(&mut self, c: char, pos: usize) {
        if !self.vim_active() {
            return;
        }
        // Runs on every edit: avoid cloning the buffer name once its map exists.
        if let Some(m) = self.vim.marks.get_mut(&self.active.name) {
            m.insert(c, pos);
        } else {
            self.vim
                .marks
                .entry(self.active.name.clone())
                .or_default()
                .insert(c, pos);
        }
    }

    /// The active buffer's marks, for the snapshot (`mark-position`): the
    /// local ones plus any file mark that points into this buffer.
    pub(in crate::editor) fn active_marks(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = self
            .vim
            .marks
            .get(&self.active.name)
            .map(|m| m.iter().map(|(c, p)| (c.to_string(), *p)).collect())
            .unwrap_or_default();
        for (c, g) in &self.vim.global_marks {
            if g.buffer == self.active.name {
                out.push((c.to_string(), g.pos));
            }
        }
        out
    }

    /// `m{x}`.
    pub(in crate::editor) fn evil_set_mark(&mut self, r: &str, cx: &mut Context<Self>) {
        let Some(c) = reg_char(r).filter(|c| is_mark(*c)) else {
            self.echo(format!("Invalid mark: {r}"), cx);
            return;
        };
        let pos = self.point();
        let c = normalize_mark(c);
        if c.is_ascii_uppercase() {
            self.vim.global_marks.insert(
                c,
                GlobalMark {
                    buffer: self.active.name.clone(),
                    path: self.active.path.clone(),
                    pos,
                },
            );
        } else {
            self.vim
                .marks
                .entry(self.active.name.clone())
                .or_default()
                .insert(c, pos);
        }
    }

    /// Show the buffer a jump / file mark points into: switch to it by name,
    /// or revisit its file. A file whose read is still in flight gets
    /// [`Target::Deferred`] — `pos` is applied once it opens; a buffer that
    /// no longer exists (and has no file to revisit) gets [`Target::Gone`].
    fn visit_position_buffer(
        &mut self,
        buffer: &str,
        path: Option<&std::path::PathBuf>,
        pos: usize,
        exact: bool,
        cx: &mut Context<Self>,
    ) -> Target {
        if buffer == self.active.name {
            return Target::Here;
        }
        if self.inactive.iter().any(|d| d.name == buffer) {
            self.switch_to_buffer(buffer, cx);
            return Target::Here;
        }
        // A fileless buffer is identified by its name alone: it is gone.
        let Some(path) = path else {
            return Target::Gone;
        };
        // Already open under another name: find_file switches synchronously.
        self.find_file(&path.to_string_lossy(), cx);
        if self.active.path.as_ref() == Some(path) {
            return Target::Here;
        }
        self.goto_when_visiting(path.clone(), pos, exact, cx);
        Target::Deferred
    }

    /// Land on byte `pos` (`exact` false: that line's first non-blank) of the
    /// file `path` once its buffer — opening asynchronously — is current,
    /// through Scheme's `goto-when-visiting`. That takes a line and column, so
    /// they are read off the file (off the UI thread).
    fn goto_when_visiting(
        &mut self,
        path: std::path::PathBuf,
        pos: usize,
        exact: bool,
        cx: &mut Context<Self>,
    ) {
        let read_path = path.clone();
        let read = cx
            .background_executor()
            .spawn(async move { std::fs::read_to_string(&read_path) });
        cx.spawn(async move |this, cx| {
            let text = read.await.unwrap_or_default();
            let (line0, col) = line_col_at(&text, pos, exact);
            this.update(cx, |editor, _| {
                let expr = format!(
                    "(goto-when-visiting \"\" {} {line0} {col})",
                    steel_quote(&path.to_string_lossy())
                );
                editor.script.dispatch(&expr, false);
            })
            .ok();
        })
        .detach();
    }

    /// Where mark `c` (already normalized) is in the active buffer, without
    /// switching buffers: a local mark, or a file mark pointing here.
    pub(in crate::editor) fn mark_pos_in_active(&self, c: char) -> Option<usize> {
        if c.is_ascii_uppercase() {
            self.vim
                .global_marks
                .get(&c)
                .filter(|g| g.buffer == self.active.name)
                .map(|g| g.pos)
        } else {
            self.vim
                .marks
                .get(&self.active.name)
                .and_then(|m| m.get(&c))
                .copied()
        }
    }

    /// Where mark `c` is, switching to its buffer first for a file mark in
    /// another buffer. [`MarkErr::Missing`] (with an echo) when unset or
    /// gone; [`MarkErr::Deferred`] when the mark's file is still opening (the
    /// jump then lands once it is open).
    fn resolve_mark(
        &mut self,
        c: char,
        exact: bool,
        cx: &mut Context<Self>,
    ) -> Result<usize, MarkErr> {
        let c = normalize_mark(c);
        if c.is_ascii_uppercase() {
            let Some(g) = self.vim.global_marks.get(&c).cloned() else {
                self.echo(format!("Mark not set: {c}"), cx);
                return Err(MarkErr::Missing);
            };
            if g.buffer != self.active.name {
                match self.visit_position_buffer(&g.buffer, g.path.as_ref(), g.pos, exact, cx) {
                    Target::Here => {}
                    Target::Deferred => return Err(MarkErr::Deferred),
                    Target::Gone => {
                        self.echo(format!("Mark {c}: buffer is gone"), cx);
                        return Err(MarkErr::Missing);
                    }
                }
                // The buffer may have been reopened under a new name.
                if let Some(m) = self.vim.global_marks.get_mut(&c) {
                    m.buffer = self.active.name.clone();
                }
            }
            return Ok(g.pos.min(self.active.buffer.len()));
        }
        match self.mark_pos_in_active(c) {
            Some(p) => Ok(p.min(self.active.buffer.len())),
            None => {
                self.echo(format!("Mark not set: {c}"), cx);
                Err(MarkErr::Missing)
            }
        }
    }

    /// `` `x `` (exact) / `'x` (line, first non-blank): jump to a mark. The
    /// jump is recorded, so `''` comes back.
    pub(in crate::editor) fn evil_goto_mark(
        &mut self,
        r: &str,
        exact: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = reg_char(r) else {
            return;
        };
        let from_buffer = self.active.name.clone();
        let from = self.point();
        let pos = match self.resolve_mark(c, exact, cx) {
            Ok(pos) => pos,
            Err(MarkErr::Deferred) => {
                // Landing once its file opens: record where we were.
                self.push_jump(Jump {
                    buffer: from_buffer,
                    path: None,
                    pos: from,
                });
                return;
            }
            Err(MarkErr::Missing) => return,
        };
        let target = if exact {
            pos
        } else {
            self.first_non_blank(pos)
        };
        // Record the jump in the buffer we left (it may differ now).
        self.push_jump(Jump {
            buffer: from_buffer.clone(),
            path: None,
            pos: from,
        });
        if from_buffer == self.active.name {
            self.set_auto_mark('\'', from);
        }
        self.goto(target, cx);
        self.evil_clamp_cursor();
    }

    /// Add a jump-list entry (deduplicating the same line) and reset the
    /// C-o cursor to the end, as Vim does.
    pub(in crate::editor) fn push_jump(&mut self, mut jump: Jump) {
        if jump.path.is_none() {
            jump.path = if jump.buffer == self.active.name {
                self.active.path.clone()
            } else {
                self.inactive
                    .iter()
                    .find(|d| d.name == jump.buffer)
                    .and_then(|d| d.path.clone())
            };
        }
        let line_of = |ed: &Self, j: &Jump| -> Option<usize> {
            (j.buffer == ed.active.name).then(|| ed.active.buffer.line_index_at_byte(j.pos))
        };
        let new_line = line_of(self, &jump);
        let jumps = std::mem::take(&mut self.vim.jumps);
        let mut kept: Vec<Jump> = jumps
            .into_iter()
            .filter(|j| {
                !(j.buffer == jump.buffer && new_line.is_some() && line_of(self, j) == new_line)
            })
            .collect();
        kept.push(jump);
        if kept.len() > 100 {
            kept.remove(0);
        }
        self.vim.jump_idx = kept.len();
        self.vim.jumps = kept;
    }

    /// A jump command is about to run: remember where we were (jump list and
    /// the `''` mark).
    pub(in crate::editor) fn record_jump(&mut self) {
        if self.evil == EvilState::Disabled {
            return;
        }
        let pos = self.point();
        self.set_auto_mark('\'', pos);
        self.push_jump(Jump {
            buffer: self.active.name.clone(),
            path: None,
            pos,
        });
    }

    /// Whether `expr` runs a registered jump command.
    pub(in crate::editor) fn is_jump_expr(&self, expr: &str) -> bool {
        self.vim.jump_commands.contains(expr_head(expr))
    }

    /// C-o (`forward` false) / C-i, Tab (`forward` true): walk the jump list.
    /// The first C-o from the newest end records where you are, so C-i can
    /// come back to it.
    pub(in crate::editor) fn evil_jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        let target = if forward {
            let t = self.vim.jump_idx + 1;
            if t >= self.vim.jumps.len() {
                self.echo("At the newest jump", cx);
                return;
            }
            t
        } else {
            if self.vim.jump_idx >= self.vim.jumps.len() {
                let pos = self.point();
                self.push_jump(Jump {
                    buffer: self.active.name.clone(),
                    path: None,
                    pos,
                });
                // Now the newest entry is where we stand; step past it.
                self.vim.jump_idx = self.vim.jumps.len() - 1;
            }
            if self.vim.jump_idx == 0 {
                self.echo("At the oldest jump", cx);
                return;
            }
            self.vim.jump_idx - 1
        };
        let jump = self.vim.jumps[target].clone();
        match self.visit_position_buffer(&jump.buffer, jump.path.as_ref(), jump.pos, true, cx) {
            Target::Here => {}
            Target::Deferred => {
                // Its file is opening; the position applies once it is open.
                self.vim.jump_idx = target;
                return;
            }
            Target::Gone => {
                // The buffer is gone: drop the entry and keep walking.
                self.vim.jumps.remove(target);
                if !forward {
                    self.vim.jump_idx = target;
                }
                self.echo("Jump target buffer is gone", cx);
                return;
            }
        }
        self.vim.jump_idx = target;
        let pos = jump.pos.min(self.active.buffer.len());
        self.move_to(pos, cx);
        self.evil_clamp_cursor();
    }

    /// `:jumps`.
    pub(in crate::editor) fn show_jumps(&mut self, cx: &mut Context<Self>) {
        let mut lines = vec![" jump line  col file/text".to_string()];
        let cur = self.vim.jump_idx;
        for (i, j) in self.vim.jumps.iter().enumerate() {
            let dist = i.abs_diff(cur);
            let (line, col, what) = if j.buffer == self.active.name {
                let (l, c, text) = self.line_text_at(j.pos);
                (l + 1, c, text)
            } else {
                (0, 0, j.buffer.clone())
            };
            lines.push(format!("{dist:>5} {line:>5} {col:>4} {what}"));
        }
        if cur >= self.vim.jumps.len() {
            lines.push(">".into());
        }
        self.show_listing("*jumps*", &lines, cx);
    }

    /// `:marks [names]`.
    pub(in crate::editor) fn show_marks(&mut self, only: &str, cx: &mut Context<Self>) {
        let want = |c: char| only.is_empty() || only.contains(c);
        let mut rows: Vec<(char, String, usize, usize, String)> = Vec::new();
        if let Some(m) = self.vim.marks.get(&self.active.name) {
            for (&c, &p) in m {
                let (line, col, text) = self.line_text_at(p);
                rows.push((c, String::new(), line + 1, col, text));
            }
        }
        for (&c, g) in &self.vim.global_marks {
            let file = g
                .path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| g.buffer.clone());
            let (line, col) = if g.buffer == self.active.name {
                self.active
                    .buffer
                    .byte_to_position(g.pos.min(self.active.buffer.len()))
            } else {
                self.inactive
                    .iter()
                    .find(|d| d.name == g.buffer)
                    .map(|d| d.buffer.byte_to_position(g.pos.min(d.buffer.len())))
                    .unwrap_or((0, 0))
            };
            rows.push((c, file, line + 1, col, String::new()));
        }
        rows.retain(|r| want(r.0));
        rows.sort_by_key(|r| (r.0.is_ascii_alphabetic(), r.0.is_ascii_uppercase(), r.0));
        let mut lines = vec!["mark line  col file/text".to_string()];
        for (c, file, line, col, text) in rows {
            let what = if file.is_empty() { text } else { file };
            lines.push(format!(" {c} {line:>6} {col:>4} {what}"));
        }
        self.show_listing("*marks*", &lines, cx);
    }

    /// `:delmarks a b` / `:delm!` (all lowercase marks of this buffer).
    pub(in crate::editor) fn delete_marks(
        &mut self,
        arg: &str,
        bang: bool,
        cx: &mut Context<Self>,
    ) {
        if bang {
            if let Some(m) = self.vim.marks.get_mut(&self.active.name) {
                m.retain(|c, _| !c.is_ascii_lowercase());
            }
            return;
        }
        let mut names: Vec<char> = Vec::new();
        let chars: Vec<char> = arg.chars().filter(|c| !c.is_whitespace()).collect();
        let mut i = 0;
        while i < chars.len() {
            if i + 2 < chars.len() && chars[i + 1] == '-' {
                for c in chars[i]..=chars[i + 2] {
                    names.push(c);
                }
                i += 3;
            } else {
                names.push(chars[i]);
                i += 1;
            }
        }
        if names.is_empty() {
            self.echo("Argument required", cx);
            return;
        }
        for c in names {
            if c.is_ascii_uppercase() {
                self.vim.global_marks.remove(&c);
            } else if let Some(m) = self.vim.marks.get_mut(&self.active.name) {
                m.remove(&c);
            }
        }
    }

    /// `gv`: reselect the last Visual area (from the `<` `>` marks).
    pub(in crate::editor) fn evil_reselect_visual(&mut self, cx: &mut Context<Self>) {
        let marks = self.vim.marks.get(&self.active.name);
        let (Some(&s), Some(&e)) = (
            marks.and_then(|m| m.get(&'<')),
            marks.and_then(|m| m.get(&'>')),
        ) else {
            self.echo("No previous visual selection", cx);
            return;
        };
        let len = self.active.buffer.len();
        let (s, e) = (s.min(len), e.min(len));
        self.evil = self.vim.last_visual.unwrap_or(EvilState::Visual);
        self.active.mark_active = true;
        self.active.selected_range = s..e;
        self.active.selection_reversed = false;
        self.ensure_cursor_visible();
        cx.notify();
    }

    /// In a Visual state: remember the area for `'<` `'>` and `gv`.
    pub(in crate::editor) fn note_visual_exit(&mut self) {
        if !matches!(
            self.evil,
            EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
        ) || self.modal_helix
        {
            return;
        }
        let r = self.active.selected_range.clone();
        self.vim.last_visual = Some(self.evil);
        self.set_auto_mark('<', r.start);
        self.set_auto_mark('>', r.end);
    }
}
