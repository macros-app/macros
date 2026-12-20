//! Vim keyboard macros, repeat, and operator/capture dispatch on [`Editor`].

use gpui::{Context, Keystroke, SharedString};

use super::super::input::Handled;
use super::super::*;
use super::*;

impl Editor {
    // --- macros ------------------------------------------------------------

    /// `qx`: record a keyboard macro into register x (`qA` appends to a).
    pub(in crate::editor) fn evil_macro_record(&mut self, r: &str, cx: &mut Context<Self>) {
        let Some(c) = reg_char(r).filter(|c| c.is_ascii_alphanumeric() || *c == '"') else {
            self.echo(format!("Invalid macro register: {r}"), cx);
            return;
        };
        self.start_kbd_macro(cx);
        self.vim.macro_register = Some(c);
        self.echo(format!("recording @{c}"), cx);
    }

    /// `@x` (count-aware): replay the macro in register x; `@@` repeats the
    /// last one played, `@:` the last ex command.
    pub(in crate::editor) fn evil_macro_play(&mut self, r: &str, cx: &mut Context<Self>) {
        let n = self.prefix_count.max(1);
        let Some(mut c) = reg_char(r) else {
            return;
        };
        if c == ':' {
            let ex = self.vim.last_ex.clone();
            if ex.is_empty() {
                self.echo("No previous command line", cx);
            }
            for _ in 0..n {
                if ex.is_empty() {
                    break;
                }
                self.run_ex_command(&ex, cx);
            }
            return;
        }
        if c == '@' {
            match self.vim.last_macro_register {
                Some(last) => c = last,
                None => {
                    // No register macro yet: the anonymous `C-x (` one.
                    let events = self.last_macro.clone();
                    let all: Vec<MacroEvent> = (0..n).flat_map(|_| events.clone()).collect();
                    self.replay_events(all, false, cx);
                    return;
                }
            }
        }
        let lower = c.to_ascii_lowercase();
        let Some(events) = self.vim.macros.get(&lower).cloned() else {
            self.echo(format!("Register {lower} holds no macro"), cx);
            return;
        };
        self.vim.last_macro_register = Some(lower);
        let all: Vec<MacroEvent> = (0..n).flat_map(|_| events.clone()).collect();
        self.replay_events(all, false, cx);
    }

    /// Drop the event just recorded (a `read-char` arming command — the
    /// resolved callback is recorded in its place).
    pub(in crate::editor) fn unrecord_last_event(&mut self) {
        if self.vim.replay.is_some() {
            return;
        }
        if let Some(events) = self.macro_recording.as_mut() {
            events.pop();
        }
        if let Some(dot) = self.vim.dot.as_mut() {
            dot.events.pop();
        }
    }

    /// The edit tick of the buffer named `name` (active or not).
    fn buffer_tick_of(&self, name: &str) -> Option<u64> {
        if self.active.name == name {
            return Some(self.active.buffer.tick());
        }
        self.inactive
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.buffer.tick())
    }

    /// Close the current `.` recording: keep it as the last change when its
    /// buffer was edited.
    fn dot_finalize(&mut self) {
        let Some(rec) = self.vim.dot.take() else {
            return;
        };
        if rec.unrepeatable || rec.events.is_empty() {
            return;
        }
        let changed = self
            .buffer_tick_of(&rec.buffer)
            .is_some_and(|t| t != rec.tick);
        let neutral = rec.events.iter().any(|e| match e {
            MacroEvent::Command(x) | MacroEvent::Counted(x, _) => is_repeat_neutral(x),
            MacroEvent::Text(_) | MacroEvent::Key(_) => false,
        });
        if changed && !neutral {
            self.vim.last_change = rec.events;
        }
    }

    /// A Normal-state command is starting (its key just resolved to `expr`):
    /// finish recording the previous one and start recording this one.
    pub(in crate::editor) fn dot_boundary(&mut self, expr: &str) {
        if self.vim.replay.is_some() {
            return;
        }
        let register_prefix = is_register_prefix(expr);
        if let Some(rec) = self.vim.dot.as_mut()
            && rec.prefix_only
        {
            // `"a` then `dd`: one command.
            rec.prefix_only = register_prefix;
            return;
        }
        self.dot_finalize();
        self.vim.cmd_undo_base = Some(self.undo_base());
        if expr.trim() == "(evil-repeat)" {
            return; // `.` itself is never recorded
        }
        self.vim.dot = Some(DotRec::new(self, register_prefix, false));
    }

    /// The current command can't be repeated by replaying its keys (a mouse
    /// selection made it).
    pub(in crate::editor) fn dot_unrepeatable(&mut self) {
        self.dot_finalize();
        self.vim.dot = Some(DotRec::new(self, false, true));
    }

    /// Escape out of Insert: the whole session (and the command that opened
    /// it) becomes one undo step.
    pub(in crate::editor) fn squash_insert_session(&mut self) {
        if self.vim.replay.is_some() {
            return;
        }
        if let Some(base) = self.vim.cmd_undo_base.take() {
            self.squash_undo_since(&base);
        }
    }

    /// Vim `.`: replay the last change, with `3.` overriding its count. The
    /// replay is one undo step.
    pub(in crate::editor) fn evil_repeat(&mut self, cx: &mut Context<Self>) {
        // A `.` typed before the next command boundary closes the change
        // being recorded first, so it repeats what was just done.
        self.dot_finalize();
        let mut events = self.vim.last_change.clone();
        if events.is_empty() {
            self.echo("No previous change to repeat", cx);
            return;
        }
        if self.prefix_count > 0 {
            override_count(&mut events, self.prefix_count);
            self.vim.last_change = events.clone();
        }
        self.replay_events(events, true, cx);
    }

    /// Replay recorded events (a macro, `.`). Nested replays (`.` inside a
    /// macro, `@b` inside `@a`) splice their events in front of the rest.
    pub(in crate::editor) fn replay_events(
        &mut self,
        events: Vec<MacroEvent>,
        squash: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(r) = self.vim.replay.as_mut() {
            for ev in events.into_iter().rev() {
                r.queue.push_front(ev);
            }
            return;
        }
        self.vim.replay = Some(Replay {
            queue: events.into(),
            waiting: false,
            undo_base: squash.then(|| self.undo_base()),
        });
        self.replay_pump(cx);
    }

    /// `(replay-step)`: the async command the replay was waiting on applied.
    pub(in crate::editor) fn replay_step(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.vim.replay.as_mut() {
            r.waiting = false;
        }
        self.replay_pump(cx);
    }

    fn replay_pump(&mut self, cx: &mut Context<Self>) {
        loop {
            let Some(r) = self.vim.replay.as_mut() else {
                return;
            };
            if r.waiting {
                return;
            }
            let Some(ev) = r.queue.pop_front() else {
                let r = self.vim.replay.take().expect("replay");
                if let Some(base) = r.undo_base {
                    self.squash_undo_since(&base);
                }
                return;
            };
            self.vim.went_async = false;
            match ev {
                MacroEvent::Text(text) => self.insert_text(&text, cx),
                MacroEvent::Key(tok) => self.replay_key(&tok, cx),
                MacroEvent::Command(expr) => self.run_script(&expr, cx),
                MacroEvent::Counted(expr, n) => {
                    if self.count_aware.contains(expr_head(&expr))
                        || self.script.builtins_for(&expr).is_some()
                    {
                        self.run_counted(&expr, n, cx);
                    } else {
                        // A chained repeat would finish asynchronously in
                        // several steps; replay it as N single runs instead.
                        if let Some(r) = self.vim.replay.as_mut() {
                            for _ in 0..n.min(10_000) {
                                r.queue.push_front(MacroEvent::Command(expr.clone()));
                            }
                        }
                        continue;
                    }
                }
            }
            if std::mem::take(&mut self.vim.went_async)
                && let Some(r) = self.vim.replay.as_mut()
            {
                r.waiting = true;
                // FIFO engine: this runs after the command just dispatched,
                // and its outcome applies after that command's.
                self.script.dispatch("(replay-step)", false);
            }
        }
    }

    /// Route a key-resolved evil binding that needs more input before it can
    /// run: a `%c` argument capture, or an operator (`evil-operator`) that now
    /// waits for its motion. Returns true when it took the binding (nothing
    /// should be dispatched yet).
    pub(in crate::editor) fn evil_route_binding(
        &mut self,
        expr: &str,
        keys: &str,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if expr.contains(CHAR_ARG) {
            self.vim.capture = Some(Capture {
                expr: expr.to_string(),
                count,
                op: None,
            });
            let n = count.map(|n| n.to_string()).unwrap_or_default();
            self.status = format!("{n}{}-", pretty_sequence(keys)).into();
            cx.notify();
            return true;
        }
        let Some(op) = parse_operator_expr(expr) else {
            return false;
        };
        if self.evil == EvilState::Normal {
            self.vim.op = Some(OpPending {
                op,
                keys: keys.to_string(),
                count,
                force: None,
            });
            self.echo_operator_pending(cx);
        } else {
            // Visual states: the operator applies to the selection right away.
            let expr = format!("(evil-visual-operator {})", steel_quote(&op));
            self.dispatch_counted(&expr, count, cx);
        }
        true
    }

    fn echo_operator_pending(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = &self.vim.op {
            let n = op.count.map(|n| n.to_string()).unwrap_or_default();
            let m = self.modal_count.map(|n| n.to_string()).unwrap_or_default();
            let force = op.force.map_or("", Force::key);
            let pend = if self.pending_keys.is_empty() {
                String::new()
            } else {
                format!("{} ", pretty_sequence(&self.pending_keys.join(" ")))
            };
            self.status = format!("{n}{}{force}{m}{pend}-", pretty_sequence(&op.keys)).into();
        }
        cx.notify();
    }

    /// Abandon a pending operator / capture (Escape, an unbound key).
    pub(in crate::editor) fn evil_cancel_pending(&mut self, cx: &mut Context<Self>) {
        self.vim.op = None;
        self.vim.capture = None;
        self.pending_keys.clear();
        self.modal_count = None;
        self.status = SharedString::default();
        cx.notify();
    }

    /// Run an operator over a resolved motion expression.
    pub(in crate::editor) fn evil_run_operator(
        &mut self,
        op: OpPending,
        motion_count: Option<usize>,
        motion: &str,
        cx: &mut Context<Self>,
    ) {
        let expr = compose_operate(&op, motion_count, motion);
        self.status = SharedString::default();
        self.dispatch_recorded(&expr, cx);
    }

    /// Operator-pending keys: counts, `v`/`V` forcing, the doubled operator
    /// (`dd`), and the motion / text-object keymap. Anything unbound cancels
    /// the operator, as in Vim.
    pub(in crate::editor) fn key_operator_pending(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        let chord = chord_string(ks);
        cx.stop_propagation();
        if chord == "escape" || chord == "ctrl-g" || chord == "ctrl-c" {
            self.evil_cancel_pending(cx);
            return Handled::Yes;
        }
        let plain = !ks.modifiers.control && !ks.modifiers.alt;
        if self.pending_keys.is_empty()
            && plain
            && let Some(d) = Self::ascii_digit(&chord)
            && (d != 0 || self.modal_count.is_some())
        {
            let n = self.modal_count.unwrap_or(0).saturating_mul(10) + d as usize;
            self.modal_count = Some(n.min(10_000));
            self.echo_operator_pending(cx);
            return Handled::Yes;
        }
        let Some(mut op) = self.vim.op.take() else {
            return Handled::No;
        };
        if self.pending_keys.is_empty() && (chord == "v" || chord == "shift-v") {
            op.force = Some(if chord == "v" {
                Force::Char
            } else {
                Force::Line
            });
            self.vim.op = Some(op);
            self.echo_operator_pending(cx);
            return Handled::Yes;
        }
        let candidate = if self.pending_keys.is_empty() {
            chord.clone()
        } else {
            format!("{} {}", self.pending_keys.join(" "), chord)
        };
        // The doubled operator: `dd`, `>>`, `gUgU`, and `gUU` (its last key).
        let last_key = op.keys.rsplit(' ').next().unwrap_or("");
        if candidate == op.keys || (self.pending_keys.is_empty() && chord == last_key) {
            self.pending_keys.clear();
            let count = self.modal_count.take();
            self.evil_run_operator(op, count, "(evil-motion \"line\")", cx);
            return Handled::Yes;
        }
        if let Some(expr) = self
            .keymap
            .resolve_evil(OPERATOR_KEYMAP, &self.active.modes, &candidate)
            .map(str::to_string)
        {
            self.pending_keys.clear();
            let count = self.modal_count.take();
            if expr.contains(CHAR_ARG) {
                self.vim.capture = Some(Capture {
                    expr,
                    count,
                    op: Some(op),
                });
                self.status = format!("{}-", pretty_sequence(&candidate)).into();
                cx.notify();
            } else if let Some(forward) = search_prompt_expr(&expr) {
                // `d/foo<RET>`: read the pattern, then run the operator.
                self.vim.op = Some(op);
                self.vim.search_count = count;
                let prompt = if forward { "/" } else { "?" };
                self.open_minibuffer(
                    prompt,
                    MinibufferPurpose::OperatorSearch(Direction::from_forward(forward)),
                    "",
                    cx,
                );
            } else {
                self.evil_run_operator(op, count, &expr, cx);
            }
            return Handled::Yes;
        }
        if self
            .keymap
            .is_prefix_evil(OPERATOR_KEYMAP, &self.active.modes, &candidate)
        {
            self.pending_keys.push(chord);
            self.vim.op = Some(op);
            self.echo_operator_pending(cx);
            return Handled::Yes;
        }
        // Not a motion: the whole command is aborted.
        self.evil_cancel_pending(cx);
        Handled::Yes
    }

    /// The one-keystroke argument of a `%c` binding (`ma`, `"a`, `dfx`). A
    /// printable key fills it in; anything else cancels.
    pub(in crate::editor) fn key_evil_capture(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> Handled {
        let Some(capture) = self.vim.capture.take() else {
            return Handled::No;
        };
        cx.stop_propagation();
        self.status = SharedString::default();
        let is_text = ks.key_char.is_some()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform;
        let ch = match ks.key_char.clone() {
            Some(ch) if is_text => ch,
            _ => {
                self.evil_cancel_pending(cx);
                return Handled::Yes;
            }
        };
        let expr = fill_char_arg(&capture.expr, &ch);
        match capture.op {
            Some(op) => self.evil_run_operator(op, capture.count, &expr, cx),
            None => {
                if !self.evil_route_binding(&expr, "", capture.count, cx) {
                    self.dispatch_counted(&expr, capture.count, cx);
                }
            }
        }
        cx.notify();
        Handled::Yes
    }

    /// `d/pat<RET>` / `d?pat<RET>`: the minibuffer submitted the pattern.
    pub(in crate::editor) fn evil_operator_search_submit(
        &mut self,
        forward: bool,
        input: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(op) = self.vim.op.take() else {
            return;
        };
        let count = self.vim.search_count.take();
        let pattern = if input.is_empty() {
            self.search_query.clone().unwrap_or_default()
        } else {
            input.to_string()
        };
        if pattern.is_empty() {
            return;
        }
        let motion = format!(
            "(evil-motion-search {} {})",
            steel_quote(&pattern),
            if forward { "#t" } else { "#f" }
        );
        self.evil_run_operator(op, count, &motion, cx);
    }
}

/// `(evil-op-search "/")` / `(evil-op-search "?")` — the search motions, which
/// need the minibuffer before the operator can run.
pub(super) fn search_prompt_expr(expr: &str) -> Option<bool> {
    let (name, args) = parse_string_call(expr)?;
    if name != "evil-op-search" || args.len() != 1 {
        return None;
    }
    Some(args[0] != "?")
}
