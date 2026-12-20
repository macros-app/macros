//! Vim-grammar infrastructure for evil mode: operator-pending state, one-key
//! argument capture (`%c` bindings), and the routing that turns `2d3w` into a
//! single Scheme call. The motions/operators themselves live in
//! `scheme/evil.scm`; Rust only owns the parts that must be synchronous with
//! keystrokes (which keymap the next key resolves against, what counts were
//! typed), so the composed command is self-contained — a macro or `.` replays
//! it without any of this state.

use gpui::Context;

mod macros;
#[cfg(test)]
use macros::search_prompt_expr;
mod marks;

use super::*;

/// The keymap motions and text objects resolve against while an operator is
/// pending (`d`, `c`, `y`, `>`, `gU`, …). Like the other evil keymaps it may be
/// shadowed per major mode (`evil-operator:<major>`).
pub(super) const OPERATOR_KEYMAP: &str = "evil-operator";

/// The placeholder a binding uses for a one-keystroke argument: `m` is bound to
/// `evil-set-mark %c`, so `ma` runs `(evil-set-mark "a")`.
pub(super) const CHAR_ARG: &str = "%c";

/// An operator waiting for its motion (`d` typed, `w` not yet).
#[derive(Clone, Debug)]
pub(super) struct OpPending {
    /// Operator name handed to Scheme's `evil-operate` ("delete", "change", …).
    pub op: String,
    /// The key sequence that started it — typing it again (`dd`, `gUgU`), or
    /// its last key (`gUU`), means "the current line(s)".
    pub keys: String,
    /// The count typed before the operator (`2` in `2d3w`).
    pub count: Option<usize>,
    /// `v` / `V` typed after the operator: force charwise / linewise.
    pub force: Option<Force>,
}

/// An operator's forced motion type (`dv…` / `dV…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Force {
    Char,
    Line,
}

impl Force {
    /// The key that forces it — also how `evil-operate` receives it.
    pub fn key(self) -> &'static str {
        match self {
            Force::Char => "v",
            Force::Line => "V",
        }
    }
}

/// A binding waiting for its one-key argument (`%c`).
#[derive(Clone, Debug)]
pub(super) struct Capture {
    pub expr: String,
    pub count: Option<usize>,
    /// Set when the capture is a motion of a pending operator (`dfx`, `d'a`).
    pub op: Option<OpPending>,
}

/// All Vim-grammar state hung off the editor.
#[derive(Default)]
pub(super) struct VimState {
    pub op: Option<OpPending>,
    pub capture: Option<Capture>,
    /// The motion count typed before an operator's `/` / `?` search motion,
    /// held while the minibuffer reads the pattern.
    pub search_count: Option<usize>,
    /// Set by `run_script` whenever it hands a command to the engine thread
    /// (its commands apply later) — a replay then waits for the sentinel.
    pub went_async: bool,
    /// The Normal-state command being recorded for `.` (from its first key
    /// through any Insert session it opens).
    pub dot: Option<DotRec>,
    /// The last command that changed the buffer — what `.` replays.
    pub last_change: Vec<MacroEvent>,
    /// A replay in progress (macro / `.`).
    pub replay: Option<Replay>,
    /// Undo state when the current Normal-state command began, so the Insert
    /// session it opens squashes into one undo step on Escape.
    pub cmd_undo_base: Option<UndoBase>,
    /// Vim registers (named, numbered, small-delete, read-only).
    pub registers: super::registers::Registers,
    /// `"x` typed: the register the next yank/delete/paste uses.
    pub pending_register: Option<char>,
    /// The register prefix was just typed — it survives one command boundary
    /// (the command it prefixes).
    pub register_armed: bool,
    /// `qx`: the register the macro being recorded goes to.
    pub macro_register: Option<char>,
    /// Macros by register (`qa` … `q`, `@a`).
    pub macros: std::collections::HashMap<char, Vec<MacroEvent>>,
    /// For `@@`.
    pub last_macro_register: Option<char>,
    /// The last ex command line (`":`, `@:`).
    pub last_ex: String,
    /// Text typed in the current Insert session (`".`).
    pub insert_acc: String,
    /// Buffer-local marks by buffer name: `a`–`z` plus the automatic ones
    /// (`'` previous context, `[` `]` last change/yank, `<` `>` last visual,
    /// `.` last change, `^` last insert). Byte positions, shifted on edits.
    pub marks: std::collections::HashMap<String, std::collections::HashMap<char, usize>>,
    /// File marks `A`–`Z`: buffer (and file, to reopen it) + position.
    pub global_marks: std::collections::HashMap<char, GlobalMark>,
    /// The jump list (oldest first) and the C-o / C-i cursor into it.
    pub jumps: Vec<Jump>,
    pub jump_idx: usize,
    /// Command names whose execution is a jump (`set-jump-command!`).
    pub jump_commands: std::collections::HashSet<String>,
    /// The last Visual state, for `gv`.
    pub last_visual: Option<EvilState>,
    /// The last `:s` (for `:s`, `&`, `:&&`, `g&`).
    pub last_sub: Option<super::ex::LastSub>,
    /// An interactive `:s///c` in progress.
    pub sub_confirm: Option<super::ex::SubConfirm>,
    /// `:g` line anchors: line starts that shift with edits; `None` once the
    /// line was deleted.
    pub ex_anchors: Vec<Option<usize>>,
}

/// A file mark (`mA`).
#[derive(Clone, Debug)]
pub(super) struct GlobalMark {
    pub buffer: String,
    pub path: Option<std::path::PathBuf>,
    pub pos: usize,
}

/// Outcome of showing the buffer a mark / jump points into.
enum Target {
    /// It is the active buffer now.
    Here,
    /// Its file is still opening; the position is applied when it opens.
    Deferred,
    /// No such buffer, and no file to revisit.
    Gone,
}

/// 0-based line and byte column of byte `pos` in `text` (clamped), or of
/// that line's first non-blank when `exact` is false.
fn line_col_at(text: &str, pos: usize, exact: bool) -> (usize, usize) {
    let pos = text.floor_char_boundary(pos);
    let line_start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line0 = text[..line_start].matches('\n').count();
    let col = if exact {
        pos - line_start
    } else {
        text[line_start..]
            .find(|c: char| !matches!(c, ' ' | '\t'))
            .unwrap_or(0)
    };
    (line0, col)
}

/// Marks / jumps lifted out of a block of text that is being moved (offsets
/// from the block's start; jumps by index into the jump list).
#[derive(Default)]
pub(super) struct MovedPositions {
    local: Vec<(char, usize)>,
    global: Vec<(char, usize)>,
    jumps: Vec<(usize, usize)>,
}

/// One jump-list entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Jump {
    pub buffer: String,
    pub path: Option<std::path::PathBuf>,
    pub pos: usize,
}

/// Where a position lands after the edit replacing `[start, old_end)` with
/// `new_len` bytes: after it shifts by the size change, inside it collapses to
/// `start` (the same rule as Emacs markers).
pub(super) fn shift_pos(pos: usize, start: usize, old_end: usize, new_len: usize) -> usize {
    if pos >= old_end {
        (pos + new_len).saturating_sub(old_end - start)
    } else if pos > start {
        start
    } else {
        pos
    }
}

/// `` ` `` and `'` name the same mark (the previous context).
pub(super) fn normalize_mark(c: char) -> char {
    if c == '`' { '\'' } else { c }
}

/// Why [`Editor::resolve_mark`] has no position to jump to.
enum MarkErr {
    /// Unset, or its buffer is gone (already echoed).
    Missing,
    /// The mark's file is still opening; the jump lands once it is open.
    Deferred,
}

/// Whether `c` names a settable / jumpable mark.
pub(super) fn is_mark(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\'' | '`' | '[' | ']' | '<' | '>' | '.' | '^')
}

/// A Vim-grammar call that must apply synchronously — `(name "arg")` for the
/// register / macro commands. `None` for anything else.
pub(super) fn native_command(expr: &str) -> Option<EditorCommand> {
    let (name, mut args) = parse_string_call(expr)?;
    if args.len() != 1 {
        return None;
    }
    let arg = args.pop()?;
    crate::script::EVIL_ARG_COMMANDS
        .iter()
        .find(|&&(cmd, _)| cmd == name)
        .map(|&(_, make)| make(arg))
}

/// The first char of a register argument.
fn reg_char(r: &str) -> Option<char> {
    let mut chars = r.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// The command `.` may repeat, as it is being recorded.
pub(super) struct DotRec {
    pub events: Vec<MacroEvent>,
    /// Buffer + edit tick when it began: it counts as a change only if that
    /// buffer was edited by the time the next command starts.
    pub buffer: String,
    pub tick: u64,
    /// Only a register prefix so far (`"a`): the next key continues it.
    pub prefix_only: bool,
    /// Built from a mouse selection — not reproducible by replaying keys.
    pub unrepeatable: bool,
}

impl DotRec {
    /// An empty recording of a command starting now in the active buffer.
    fn new(ed: &Editor, prefix_only: bool, unrepeatable: bool) -> Self {
        Self {
            events: Vec::new(),
            buffer: ed.active.name.clone(),
            tick: ed.active.buffer.tick(),
            prefix_only,
            unrepeatable,
        }
    }
}

/// Recorded events replayed one at a time: each async (Scheme) command must
/// apply before the next runs, or every command would read the same stale
/// pre-replay snapshot.
pub(super) struct Replay {
    pub queue: std::collections::VecDeque<MacroEvent>,
    /// An async command is in flight; `(replay-step)` resumes.
    pub waiting: bool,
    /// Squash the whole replay into one undo step (`.`).
    pub undo_base: Option<UndoBase>,
}

/// The command name a key-bound expression calls: the head symbol of
/// `(name arg …)` (or a bare `name`).
pub(super) fn expr_head(expr: &str) -> &str {
    expr.trim()
        .trim_start_matches('(')
        .split(|c: char| c.is_whitespace() || c == ')')
        .next()
        .unwrap_or("")
}

/// Whether `expr` is a `"x` register prefix rather than a command proper.
fn is_register_prefix(expr: &str) -> bool {
    expr_head(expr) == "evil-use-register"
}

/// Commands that never count as "the last change", even though they edit.
fn is_repeat_neutral(expr: &str) -> bool {
    matches!(
        expr_head(expr),
        "undo"
            | "redo"
            | "undo-tree-undo"
            | "undo-tree-redo"
            | "evil-repeat"
            | "call-last-kbd-macro"
            | "evil-macro-play"
            // these open a prompt — replaying them would ask again
            | "evil-ex-command"
            | "evil-search-forward"
            | "evil-search-backward"
    )
}

/// `(evil-operate "op" COUNT …)` (as [`compose_operate`] builds it) with
/// COUNT replaced by `n`. `None` when `expr` isn't such a call.
fn with_operate_count(expr: &str, n: usize) -> Option<String> {
    const HEAD: &str = "(evil-operate ";
    let args = expr.strip_prefix(HEAD)?;
    // Past the operator name's closing quote.
    let open = args.find('"')?;
    let close = args[open + 1..].find('"')?;
    let name_end = HEAD.len() + open + 1 + close + 1;
    let rest = expr[name_end..].trim_start();
    let tail = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    Some(format!("{} {n}{tail}", &expr[..name_end]))
}

/// `3.`: give the repeated command the new count. The operator call carries
/// its count inline; anything else becomes a counted command.
pub(super) fn override_count(events: &mut [MacroEvent], n: usize) {
    for ev in events.iter_mut() {
        match ev {
            // `"a` before the change: the register prefix, not the change.
            MacroEvent::Command(expr) if is_register_prefix(expr) => {}
            MacroEvent::Command(expr) | MacroEvent::Counted(expr, _)
                if expr.starts_with("(evil-operate ") =>
            {
                if let Some(recounted) = with_operate_count(expr, n) {
                    *ev = MacroEvent::Command(recounted);
                }
                return;
            }
            MacroEvent::Counted(_, c) => {
                *c = n;
                return;
            }
            MacroEvent::Command(expr) => {
                *ev = MacroEvent::Counted(expr.clone(), n);
                return;
            }
            MacroEvent::Text(_) | MacroEvent::Key(_) => {}
        }
    }
}

/// `(evil-operator "name")` → `name`.
pub(super) fn parse_operator_expr(expr: &str) -> Option<String> {
    let (name, args) = parse_string_call(expr)?;
    (name == "evil-operator" && args.len() == 1).then(|| args[0].clone())
}

/// Parse `(name "a" "b" …)` — a call whose arguments are all string literals.
/// `None` for anything else (nested forms, numbers, symbols).
pub(super) fn parse_string_call(expr: &str) -> Option<(String, Vec<String>)> {
    let inner = expr.trim().strip_prefix('(')?.strip_suffix(')')?;
    let inner = inner.trim_start();
    let name_end = inner
        .find(|c: char| c.is_whitespace())
        .unwrap_or(inner.len());
    let name = &inner[..name_end];
    if name.is_empty() || name.contains(['(', ')', '"']) {
        return None;
    }
    let mut rest = inner[name_end..].trim_start();
    let mut args = Vec::new();
    while !rest.is_empty() {
        let body = rest.strip_prefix('"')?;
        let mut out = String::new();
        let mut chars = body.char_indices();
        let mut end = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => {
                    let (_, n) = chars.next()?;
                    out.push(n);
                }
                '"' => {
                    end = Some(i);
                    break;
                }
                _ => out.push(c),
            }
        }
        let end = end?;
        args.push(out);
        rest = body[end + 1..].trim_start();
    }
    Some((name.to_string(), args))
}

pub(super) use crate::script::steel_quote;

/// The operator count times the motion count (`2d3w` = 6), or 0 when neither
/// was typed (so a motion can tell `G` from `1G`). Capped like the plain count.
pub(super) fn combined_count(op: Option<usize>, motion: Option<usize>) -> usize {
    match (op, motion) {
        (None, None) => 0,
        (a, b) => a
            .unwrap_or(1)
            .saturating_mul(b.unwrap_or(1))
            .clamp(1, 10_000),
    }
}

/// The self-contained Scheme call an operator + motion resolves to. A macro or
/// `.` replays exactly this string — no pending state is needed to rerun it.
pub(super) fn compose_operate(op: &OpPending, motion_count: Option<usize>, motion: &str) -> String {
    let motion = motion.trim();
    let motion = if motion.starts_with('(') {
        motion.to_string()
    } else {
        format!("({motion})")
    };
    format!(
        "(evil-operate {} {} {} (lambda () {motion}))",
        steel_quote(&op.op),
        combined_count(op.count, motion_count),
        steel_quote(op.force.map_or("", Force::key)),
    )
}

/// Substitute the captured key for the `%c` placeholder.
pub(super) fn fill_char_arg(expr: &str, ch: &str) -> String {
    expr.replacen(CHAR_ARG, &steel_quote(ch), 1)
}

impl Editor {
    /// Append an event to the keyboard macro being recorded (unless it is a
    /// macro-control command) and to the `.` recording. Nothing is recorded
    /// while a replay runs — the replayed command was recorded once already.
    pub(super) fn record_event(&mut self, ev: MacroEvent) {
        if self.vim.replay.is_some() {
            return;
        }
        self.emacs_note_event(&ev);
        let macro_ctl = matches!(&ev, MacroEvent::Command(e) | MacroEvent::Counted(e, _)
            if e.contains("kbd-macro"));
        if !macro_ctl && let Some(events) = self.macro_recording.as_mut() {
            events.push(ev.clone());
        }
        if self.evil == EvilState::Insert
            && let MacroEvent::Text(t) = &ev
        {
            self.vim.insert_acc.push_str(t);
        }
        if let Some(dot) = self.vim.dot.as_mut() {
            dot.events.push(ev);
        }
    }

    // --- registers ---------------------------------------------------------

    /// The register the next kill/paste targets (consumed), under evil only.
    pub(super) fn take_kill_register(&mut self) -> Option<char> {
        if !self.vim_active() {
            return None;
        }
        self.vim.register_armed = false;
        self.vim.pending_register.take()
    }

    /// File a yank/delete into the Vim registers (`0`, `1`–`9`, `-`, named).
    pub(super) fn note_register_kill(
        &mut self,
        kind: super::registers::KillKind,
        reg: Option<char>,
        text: &str,
    ) {
        if !self.vim_active() {
            return;
        }
        if self.kill_append {
            self.vim.registers.append_last(text);
        } else {
            let named = reg.filter(|c| c.is_ascii_alphabetic());
            self.vim.registers.record(kind, named, text);
        }
    }

    /// A Normal-state command boundary: a register prefix lives for exactly
    /// the one command after it.
    pub(super) fn register_boundary(&mut self, expr: &str) {
        if is_register_prefix(expr) {
            return;
        }
        if expr.trim() == "(keyboard-quit)" {
            self.vim.register_armed = false;
        }
        if self.vim.register_armed {
            self.vim.register_armed = false;
        } else {
            self.vim.pending_register = None;
        }
    }

    /// `"x`: select the register for the next yank/delete/paste.
    pub(super) fn evil_use_register(&mut self, r: &str, cx: &mut Context<Self>) {
        match reg_char(r).filter(|c| super::registers::is_register(*c)) {
            Some(c) => {
                self.vim.pending_register = Some(c);
                self.vim.register_armed = true;
                self.status = format!("\"{c}").into();
                cx.notify();
            }
            None => self.echo(format!("Invalid register: {r}"), cx),
        }
    }

    /// A register's contents (the clipboard for `+`/`*`, the read-only `/`
    /// and `%`, the kill ring top for `"`).
    pub(super) fn evil_register_value(
        &mut self,
        r: char,
        cx: &mut Context<Self>,
    ) -> Option<super::registers::RegValue> {
        use super::registers::RegValue;
        let v = |text: String, linewise: bool| {
            (!text.is_empty()).then_some(RegValue { text, linewise })
        };
        match r {
            '+' | '*' => {
                let text = cx.read_from_clipboard().and_then(|i| i.text())?;
                let lw = text.ends_with('\n');
                v(text, lw)
            }
            '/' => v(self.search_query.clone().unwrap_or_default(), false),
            '%' => v(
                self.active
                    .path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.active.name.clone()),
                false,
            ),
            '"' => {
                if self.sync_clipboard_into_kill_ring(cx) {
                    self.evil_yank_linewise = false;
                }
                let text = self.kill_ring.last().cloned().unwrap_or_default();
                v(text, self.evil_yank_linewise)
            }
            _ => self
                .vim
                .registers
                .get(r)
                .cloned()
                .filter(|v| !v.text.is_empty()),
        }
    }

    /// Insert-state `C-r x`: insert register x's text at point.
    pub(super) fn evil_insert_register(&mut self, r: &str, cx: &mut Context<Self>) {
        let Some(c) = reg_char(r) else {
            return;
        };
        match self.evil_register_value(c, cx) {
            Some(v) => self.insert_text(&v.text, cx),
            None => self.echo(format!("Register {c} is empty"), cx),
        }
    }

    /// `:registers` (`:reg abc` limits to those names).
    pub(super) fn show_registers(&mut self, only: &str, cx: &mut Context<Self>) {
        let want = |c: char| only.is_empty() || only.contains(c);
        let mut lines = vec!["Type Name Content".to_string()];
        let mut push = |c: char, v: &super::registers::RegValue| {
            if want(c) {
                let ty = if v.linewise { "  l " } else { "  c " };
                lines.push(format!(
                    "{ty} \"{c}   {}",
                    super::registers::display_value(&v.text)
                ));
            }
        };
        if let Some(top) = self.kill_ring.last() {
            push(
                '"',
                &super::registers::RegValue {
                    text: top.clone(),
                    linewise: self.evil_yank_linewise,
                },
            );
        }
        for (c, v) in self.vim.registers.listing() {
            push(c, &v);
        }
        if let Some(q) = self.search_query.clone() {
            push(
                '/',
                &super::registers::RegValue {
                    text: q,
                    linewise: false,
                },
            );
        }
        let mut macro_regs: Vec<char> = self.vim.macros.keys().copied().collect();
        macro_regs.sort_unstable();
        for c in macro_regs {
            if want(c) {
                let n = self.vim.macros[&c].len();
                lines.push(format!("  m  @{c}   <keyboard macro: {n} commands>"));
            }
        }
        self.show_listing("*registers*", &lines, cx);
    }

    /// Show `lines` in the read-only `help-mode` buffer `name` (the
    /// `:registers` / `:marks` / `:jumps` / `:g…p` listings).
    pub(super) fn show_listing(&mut self, name: &str, lines: &[String], cx: &mut Context<Self>) {
        let text = lines.join("\n") + "\n";
        self.render_buffer(name.into(), "help-mode".into(), text, Vec::new(), cx);
    }

    /// The LSP-style `(line, column)` of `pos` in the active buffer (clamped),
    /// and that line's text, trimmed — a `:marks` / `:jumps` row.
    fn line_text_at(&self, pos: usize) -> (usize, usize, String) {
        let buf = &self.active.buffer;
        let (line, col) = buf.byte_to_position(pos.min(buf.len()));
        let text = buf.slice_to_string(buf.line_range(line));
        (line, col, text.trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_string_calls() {
        assert_eq!(
            parse_string_call(r#"(evil-operator "delete")"#),
            Some(("evil-operator".into(), vec!["delete".into()]))
        );
        assert_eq!(
            parse_string_call(r#"(f "a\"b" "c")"#),
            Some(("f".into(), vec!["a\"b".into(), "c".into()]))
        );
        assert_eq!(parse_string_call("(f 1)"), None);
        assert_eq!(parse_string_call("(f (g))"), None);
        assert_eq!(
            parse_string_call("(evil-repeat)"),
            Some(("evil-repeat".into(), vec![]))
        );
        assert_eq!(
            parse_operator_expr(r#"(evil-operator "upcase")"#).as_deref(),
            Some("upcase")
        );
        assert_eq!(parse_operator_expr("(evil-delete-line)"), None);
    }

    #[test]
    fn composes_operator_calls() {
        let op = OpPending {
            op: "delete".into(),
            keys: "d".into(),
            count: Some(2),
            force: None,
        };
        assert_eq!(
            compose_operate(&op, Some(3), r#"(evil-motion "w")"#),
            r#"(evil-operate "delete" 6 "" (lambda () (evil-motion "w")))"#
        );
        let op = OpPending {
            count: None,
            force: Some(Force::Line),
            ..op
        };
        assert_eq!(
            compose_operate(&op, None, "evil-motion \"j\""),
            r#"(evil-operate "delete" 0 "V" (lambda () (evil-motion "j")))"#
        );
        assert_eq!(combined_count(None, Some(4)), 4);
        assert_eq!(
            fill_char_arg("(evil-motion-find \"f\" %c)", "\""),
            r#"(evil-motion-find "f" "\"")"#
        );
        assert_eq!(search_prompt_expr(r#"(evil-op-search "?")"#), Some(false));
    }

    #[test]
    fn dot_count_override_and_neutral_commands() {
        let mut ev = vec![
            MacroEvent::Command(
                r#"(evil-operate "delete" 6 "" (lambda () (evil-motion "w")))"#.into(),
            ),
            MacroEvent::Text("x".into()),
        ];
        override_count(&mut ev, 3);
        assert!(matches!(&ev[0], MacroEvent::Command(e)
            if e == r#"(evil-operate "delete" 3 "" (lambda () (evil-motion "w")))"#));
        let mut ev = vec![MacroEvent::Command("(evil-delete-char)".into())];
        override_count(&mut ev, 4);
        assert!(matches!(&ev[0], MacroEvent::Counted(e, 4) if e == "(evil-delete-char)"));
        let mut ev = vec![MacroEvent::Counted("(evil-join-line)".into(), 2)];
        override_count(&mut ev, 5);
        assert!(matches!(&ev[0], MacroEvent::Counted(_, 5)));
        // The register prefix keeps its place; the operator after it is recounted.
        let mut ev = vec![
            MacroEvent::Command(r#"(evil-use-register "a")"#.into()),
            MacroEvent::Counted(r#"(evil-operate "yank" 12 "V" (lambda () 1))"#.into(), 1),
        ];
        override_count(&mut ev, 7);
        assert!(matches!(&ev[1], MacroEvent::Command(e)
            if e == r#"(evil-operate "yank" 7 "V" (lambda () 1))"#));
        assert_eq!(expr_head(r#"(evil-goto-mark "a")"#), "evil-goto-mark");
        assert_eq!(expr_head("(undo)"), "undo");
        assert_eq!(expr_head(" redo "), "redo");
        assert!(is_repeat_neutral("(undo)"));
        assert!(is_repeat_neutral("(evil-repeat)"));
        assert!(!is_repeat_neutral("(evil-delete-char)"));
    }

    #[test]
    fn native_register_and_macro_commands() {
        assert!(matches!(
            native_command(r#"(evil-use-register "a")"#),
            Some(EditorCommand::EvilUseRegister(r)) if r == "a"
        ));
        assert!(matches!(
            native_command(r#"(evil-macro-play "@")"#),
            Some(EditorCommand::EvilMacroPlay(r)) if r == "@"
        ));
        assert!(native_command("(evil-repeat)").is_none());
        assert!(native_command(r#"(evil-operate "delete")"#).is_none());
        assert_eq!(reg_char("a"), Some('a'));
        assert_eq!(reg_char("ab"), None);
    }

    #[test]
    fn mark_positions_shift_with_edits() {
        // insert 3 bytes at 5: later marks shift, earlier stay.
        assert_eq!(shift_pos(10, 5, 5, 3), 13);
        assert_eq!(shift_pos(2, 5, 5, 3), 2);
        assert_eq!(shift_pos(5, 5, 5, 3), 8);
        // delete [4, 8): a mark inside collapses to 4; after shifts back.
        assert_eq!(shift_pos(6, 4, 8, 0), 4);
        assert_eq!(shift_pos(9, 4, 8, 0), 5);
        assert!(is_mark('a') && is_mark('Z') && is_mark('\'') && is_mark('<'));
        assert!(!is_mark('1'));
        assert!(matches!(
            native_command(r#"(evil-goto-mark-line "a")"#),
            Some(EditorCommand::EvilGotoMark(m, false)) if m == "a"
        ));
    }
}
