//! Embedded terminals for [`Editor`], extracted from the editor module for size.
//! These methods extend the same `Editor` type via an additional
//! `impl` block; cross-module entry points are `pub(super)`.

use std::sync::Arc;

use gpui::{Context, Pixels, Point, RenderImage};

use crate::terminal::{
    Side, TermEvent, TermLinkTarget, Terminal, TerminalLaunchConfig, parse_clipboard_policy,
};
use rustty::{
    ClipboardPolicy, InputEncoder, KeyEvent, KeyModifiers, KittyKeyboardFlags, SearchMatch,
    TerminalKey, TerminalModes,
};

use super::*;

/// Maximum OSC 52 clipboard write payload accepted from a terminal (4 MiB).
const MAX_OSC52_BYTES: usize = 4 * 1024 * 1024;

/// Active incremental search across a terminal's scrollback + live screen.
pub struct TerminalSearchState {
    pub term_id: u64,
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub current: Option<usize>,
    pub saved_display_offset: usize,
}

/// Active hovered link target inside a terminal pane.
#[derive(Clone)]
pub struct TerminalHoverLink {
    pub term_id: u64,
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub target: TermLinkTarget,
}

/// Map a named key string (shared by GPUI `Keystroke` and `act_*` action keys)
/// to a [`TerminalKey`] and any implicit modifiers (e.g. `"backtab"` -> Shift+Tab).
fn named_key_to_terminal_key(key: &str) -> Option<(TerminalKey, KeyModifiers)> {
    let k = match key {
        "enter" | "return" => TerminalKey::Enter,
        "escape" => TerminalKey::Escape,
        "backspace" => TerminalKey::Backspace,
        "delete" => TerminalKey::Delete,
        "insert" => TerminalKey::Insert,
        "tab" => TerminalKey::Tab,
        "backtab" => return Some((TerminalKey::Tab, KeyModifiers::SHIFT)),
        "up" => TerminalKey::Up,
        "down" => TerminalKey::Down,
        "right" => TerminalKey::Right,
        "left" => TerminalKey::Left,
        "home" => TerminalKey::Home,
        "end" => TerminalKey::End,
        "pageup" => TerminalKey::PageUp,
        "pagedown" => TerminalKey::PageDown,
        "f1" => TerminalKey::F(1),
        "f2" => TerminalKey::F(2),
        "f3" => TerminalKey::F(3),
        "f4" => TerminalKey::F(4),
        "f5" => TerminalKey::F(5),
        "f6" => TerminalKey::F(6),
        "f7" => TerminalKey::F(7),
        "f8" => TerminalKey::F(8),
        "f9" => TerminalKey::F(9),
        "f10" => TerminalKey::F(10),
        "f11" => TerminalKey::F(11),
        "f12" => TerminalKey::F(12),
        _ => return None,
    };
    Some((k, KeyModifiers::EMPTY))
}

/// Convert a GPUI [`Keystroke`] into a [`rustty::KeyEvent`]. Returns `None` for
/// keystrokes that produce no terminal input.
pub(super) fn keystroke_to_event(ks: &Keystroke) -> Option<KeyEvent> {
    let m = &ks.modifiers;
    let mut mods = KeyModifiers::EMPTY;
    if m.shift {
        mods |= KeyModifiers::SHIFT;
    }
    if m.alt {
        mods |= KeyModifiers::ALT;
    }
    if m.control {
        mods |= KeyModifiers::CONTROL;
    }
    if m.platform {
        mods |= KeyModifiers::SUPER;
    }

    let key = ks.key.as_str();
    if let Some((term_key, extra_mods)) = named_key_to_terminal_key(key) {
        return Some(KeyEvent::new(term_key, mods | extra_mods));
    }

    if m.control {
        let ch = match key {
            "space" => ' ',
            k if k.chars().count() == 1 => k.chars().next()?,
            _ => return None,
        };
        return Some(KeyEvent::new(TerminalKey::Char(ch), mods));
    }

    let text = ks
        .key_char
        .clone()
        .filter(|t| !t.is_empty())
        .or_else(|| (key.chars().count() == 1).then(|| key.to_string()))?;
    let ch = text.chars().next()?;
    let mut ev = KeyEvent::new(TerminalKey::Char(ch), mods);
    ev.text = Some(text);
    Some(ev)
}

impl Editor {
    // --- Embedded terminal ------------------------------------------------

    /// Spawn a terminal (`make-terminal`): start the PTY/shell and show it in a
    /// read-only `term-mode` buffer named `name`. If a terminal buffer of that
    /// name already exists, just switch to it (reuse the running shell).
    pub(super) fn make_terminal(
        &mut self,
        spec: crate::script::MakeTerminalArgs,
        cx: &mut Context<Self>,
    ) {
        let crate::script::MakeTerminalArgs {
            id,
            name,
            program,
            args,
            directory,
            env,
        } = spec;
        if self.terminals.values().any(|t| t.buffer_name == name) {
            self.switch_to_buffer(&name, cx);
            return;
        }

        // Initial grid size from the current cell metrics; the element re-fits it
        // on the first frame, so rough numbers are fine.
        let (cols, rows) = self.terminal_fit_size();
        let cell_w = (f32::from(self.char_width).max(1.0)) as u16;
        let cell_h = (f32::from(self.line_height).max(1.0)) as u16;
        let program = if program.trim().is_empty() {
            None
        } else {
            Some((program, args))
        };
        // Prefer an explicit directory (term.scm passes the current project's
        // root so terminals follow the title-bar project); otherwise fall back
        // to the active buffer's directory, then the resolved startup cwd
        // (which already maps `/` to `$HOME` for Dock/Finder launches).
        let cwd = if directory.trim().is_empty() {
            self.active
                .path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .or_else(|| self.active_terminal_cwd())
                .or_else(|| {
                    (!self.process_cwd.is_empty()).then(|| PathBuf::from(&self.process_cwd))
                })
        } else {
            Some(std::path::PathBuf::from(directory))
        };

        let launch = TerminalLaunchConfig::from_settings(cx.global::<crate::settings::Settings>());

        match Terminal::new(
            id,
            name.clone(),
            cols,
            rows,
            cell_w,
            cell_h,
            program,
            cwd,
            &env,
            launch,
            self.term_events_tx.clone(),
        ) {
            Ok(terminal) => {
                self.terminals.insert(id, terminal);
                // A read-only special buffer drives input routing and the mode
                // line; its rope text is unused (the grid is rendered directly).
                self.render_buffer(name, "term".to_string(), String::new(), Vec::new(), cx);
            }
            Err(e) => self.echo(format!("make-terminal: {e}"), cx),
        }
    }

    /// The live working directory (`OSC 7` or launch dir) of the active terminal, if any.
    pub(super) fn active_terminal_cwd(&self) -> Option<PathBuf> {
        let tid = self.active_terminal_id()?;
        self.terminals.get(&tid)?.cwd.clone()
    }

    /// A starting `(columns, rows)` for a new terminal from the live viewport,
    /// defaulting to 80×24 before the first frame has measured anything.
    pub(super) fn terminal_fit_size(&self) -> (usize, usize) {
        let cw = f32::from(self.char_width);
        let lh = f32::from(self.line_height);
        let cols = if cw > 0.0 {
            (f32::from(self.viewport_width) / cw) as usize
        } else {
            0
        };
        let rows = if lh > 0.0 {
            (f32::from(self.viewport_height) / lh) as usize
        } else {
            0
        };
        // Before the first frame the viewport is unmeasured; fall back to 80×24.
        (
            if cols == 0 { 80 } else { cols },
            if rows == 0 { 24 } else { rows },
        )
    }

    /// The terminal shown in pane `pane`, if its buffer is a terminal buffer.
    pub fn pane_terminal_id(&self, pane: usize) -> Option<u64> {
        let name = self.pane(pane).map(|p| p.buffer.as_str())?;
        self.terminals
            .values()
            .find(|t| t.buffer_name == name)
            .map(|t| t.id)
            .or_else(|| {
                self.multiplexer_clients
                    .remote_term_for_buffer(name)
                    .map(|rt| rt.term_id)
            })
    }

    /// The terminal in the selected pane (the live one), if any. Includes a
    /// terminal whose shell has exited — its scrollback is still readable, so
    /// copy/scroll keep working on the leftover buffer.
    pub(super) fn active_terminal_id(&self) -> Option<u64> {
        self.terminals
            .values()
            .find(|t| t.buffer_name == self.active.name)
            .map(|t| t.id)
            .or_else(|| {
                self.multiplexer_clients
                    .remote_term_for_buffer(&self.active.name)
                    .map(|rt| rt.term_id)
            })
    }

    /// The active terminal only while its shell is still running. Input paths
    /// (key grab, action keys, paste) use this so a dead terminal releases the
    /// keyboard and normal editor dispatch (M-x, C-x k, …) resumes.
    pub(super) fn active_running_terminal_id(&self) -> Option<u64> {
        self.active_terminal_id().filter(|tid| {
            if let Some(t) = self.terminals.get(tid) {
                !t.exited
            } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get(tid) {
                !rt.exited
            } else {
                false
            }
        })
    }

    /// Send already-encoded key bytes to terminal `id`, snapping the view back to
    /// the live region first (typing scrolls out of scrollback).
    pub(super) fn terminal_input(&mut self, id: u64, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self
            .terminal_search
            .as_ref()
            .is_some_and(|s| s.term_id == id)
        {
            self.terminal_search = None;
        }
        if self
            .terminal_hover
            .as_ref()
            .is_some_and(|h| h.term_id == id)
        {
            self.terminal_hover = None;
        }
        if let Some(t) = self.terminals.get(&id) {
            t.selection_clear(); // typing dismisses any mouse selection
            t.scroll_to_bottom();
            t.input(bytes);
            cx.notify();
        } else if self.multiplexer_client_send_term_input(id, bytes) {
            cx.notify();
        }
    }

    /// Encode `event` using terminal `id`'s active modes (DECCKM / Kitty
    /// keyboard flags) and send the resulting bytes to the PTY.
    pub(super) fn terminal_send_key(&mut self, id: u64, event: &KeyEvent, cx: &mut Context<Self>) {
        let bytes = if let Some(t) = self.terminals.get(&id) {
            t.encode_key(event)
        } else {
            InputEncoder::encode_key(event, &TerminalModes::default(), KittyKeyboardFlags::EMPTY)
        };
        if !bytes.is_empty() {
            self.terminal_input(id, bytes, cx);
        }
    }

    /// If a terminal is active, encode the named OS-special key and send it to
    /// the PTY, returning `true`. This is the *only* dispatch path for keys bound
    /// to GPUI actions (Backspace/Enter/Tab/arrows/…): gpui stops propagation
    /// after running an action, so `on_key_down` never sees them — the `act_*`
    /// handlers call this instead. Plain text and Ctrl/Alt chords still go through
    /// `on_key_down`'s own terminal branch.
    pub(super) fn terminal_action_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.active_running_terminal_id() else {
            return false;
        };
        let Some((term_key, mods)) = named_key_to_terminal_key(key) else {
            return false;
        };
        self.terminal_send_key(tid, &KeyEvent::new(term_key, mods), cx);
        true
    }

    /// Scroll terminal `id`'s scrollback by `delta` lines (positive = older).
    pub(super) fn terminal_scroll(&mut self, id: u64, delta: i32, cx: &mut Context<Self>) {
        if let Some(t) = self.terminals.get(&id) {
            t.scroll(delta);
            cx.notify();
        }
    }

    /// Record a terminal pane's painted geometry (called by its element each
    /// frame) so mouse positions can be mapped to grid cells.
    pub fn set_terminal_geometry(
        &mut self,
        id: u64,
        origin: Point<Pixels>,
        cell_w: Pixels,
        cell_h: Pixels,
        cols: usize,
        rows: usize,
    ) {
        self.terminal_geom.insert(
            id,
            TermGeom {
                origin,
                cell_w,
                cell_h,
                cols,
                rows,
            },
        );
    }

    /// Map a window position to a `(row, col, right_half)` cell in terminal `id`,
    /// clamped to the grid. `None` if the geometry isn't known yet.
    pub(super) fn terminal_cell_at(
        &self,
        id: u64,
        pos: Point<Pixels>,
    ) -> Option<(usize, usize, Side)> {
        let g = self.terminal_geom.get(&id)?;
        let cw = f32::from(g.cell_w).max(1.0);
        let ch = f32::from(g.cell_h).max(1.0);
        let relx = (f32::from(pos.x) - f32::from(g.origin.x)) / cw;
        let rely = (f32::from(pos.y) - f32::from(g.origin.y)) / ch;
        let col = (relx.floor().max(0.0) as usize).min(g.cols.saturating_sub(1));
        let row = (rely.floor().max(0.0) as usize).min(g.rows.saturating_sub(1));
        let side = if relx - relx.floor() >= 0.5 {
            Side::Right
        } else {
            Side::Left
        };
        Some((row, col, side))
    }

    /// Begin a mouse text selection in the terminal under `pos` (if any). Returns
    /// whether a terminal selection was started.
    pub(super) fn terminal_selection_begin(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            return false;
        };
        if pane != self.selected_pane {
            self.select_pane(pane, cx);
        }
        if let Some((row, col, side)) = self.terminal_cell_at(tid, pos)
            && let Some(t) = self.terminals.get(&tid)
        {
            t.selection_start(row, col, side);
            self.terminal_drag = Some(tid);
            cx.notify();
        }
        true
    }

    /// Extend the active terminal selection to `pos` while dragging.
    pub(super) fn terminal_selection_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(tid) = self.terminal_drag else {
            return;
        };
        if let Some((row, col, side)) = self.terminal_cell_at(tid, pos)
            && let Some(t) = self.terminals.get(&tid)
        {
            t.selection_update(row, col, side);
            cx.notify();
        }
    }

    /// Copy the active terminal's selection to the system clipboard. Returns
    /// whether a terminal was active (so the caller skips the buffer copy path).
    pub(super) fn terminal_copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.active_terminal_id() else {
            return false;
        };
        match self.terminals.get(&tid).and_then(|t| t.selection_text()) {
            Some(text) => {
                self.set_clipboard(&text, cx);
                if let Some(t) = self.terminals.get(&tid) {
                    t.selection_clear();
                }
                self.echo("Copied", cx);
                cx.notify();
            }
            None => self.echo("No selection", cx),
        }
        true
    }

    /// Paste `text` into terminal `id` (local or remote), wrapping in bracketed
    /// paste markers when Mode 2004 is enabled on the PTY. Returns whether `id`
    /// matched a known terminal.
    pub(in crate::editor) fn terminal_paste_text(
        &mut self,
        id: u64,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .terminal_search
            .as_ref()
            .is_some_and(|s| s.term_id == id)
        {
            self.terminal_search = None;
        }
        if self
            .terminal_hover
            .as_ref()
            .is_some_and(|h| h.term_id == id)
        {
            self.terminal_hover = None;
        }
        if text.is_empty() {
            return self.terminals.contains_key(&id)
                || self.multiplexer_clients.remote_terminals.contains_key(&id);
        }
        if let Some(t) = self.terminals.get(&id) {
            t.selection_clear();
            t.scroll_to_bottom();
            t.paste(text);
            cx.notify();
            true
        } else if self.multiplexer_client_send_term_paste(id, text.to_string()) {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Paste the system clipboard into the active terminal. Returns whether a
    /// terminal was active.
    pub(super) fn terminal_paste(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.active_running_terminal_id() else {
            return false;
        };
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text())
            && !text.is_empty()
        {
            self.terminal_paste_text(tid, &text, cx);
        }
        true
    }

    /// Handle OS files dragged onto a running terminal pane `tid`.
    ///
    /// - Local terminal: shell-escape and paste the local path(s) into the PTY
    ///   (matching macOS Terminal.app / Ghostty / iTerm2).
    /// - Remote multiplexed terminal: upload regular files to the host via
    ///   `POST /v1/uploads` and paste the staged host-side path(s) into the
    ///   remote PTY so server-side CLIs (like `agy`) can read them directly.
    pub(in crate::editor) fn terminal_drop_files(
        &mut self,
        tid: u64,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> bool {
        if paths.is_empty() {
            return true;
        }
        if self.terminals.get(&tid).is_some_and(|t| !t.exited) {
            let formatted = format_terminal_drop_paths(
                &paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            );
            self.terminal_paste_text(tid, &formatted, cx);
            return true;
        }
        if self
            .multiplexer_clients
            .remote_terminals
            .get(&tid)
            .is_some_and(|rt| !rt.exited)
        {
            let (dirs, files): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|p| p.is_dir());
            if files.is_empty() {
                self.echo(
                    "multiplexer: cannot drop folders into a remote terminal (drop files instead)",
                    cx,
                );
                return true;
            }
            self.multiplexer_client_upload_and_paste_files(tid, files, dirs.len(), cx);
            return true;
        }
        false
    }

    /// Re-fit terminal `id` to a measured cell grid (called by the element each
    /// frame); a no-op when the size is unchanged.
    pub fn terminal_resize_fit(
        &mut self,
        id: u64,
        cols: usize,
        rows: usize,
        cell_w: u16,
        cell_h: u16,
    ) {
        if let Some(t) = self.terminals.get_mut(&id) {
            t.resize(cols, rows, cell_w, cell_h);
        } else if self.multiplexer_clients.remote_terminals.contains_key(&id) {
            self.multiplexer_client_send_term_resize(id, cols, rows);
        }
    }

    /// A render snapshot of terminal `id`'s visible grid, with theme defaults for
    /// default-colored cells and the theme's 16 ANSI system colors.
    pub fn terminal_snapshot(
        &self,
        id: u64,
        default_fg: u32,
        default_bg: u32,
        ansi: &[u32; 16],
        bold_is_bright: bool,
    ) -> Option<crate::terminal::TermSnapshot> {
        self.terminals
            .get(&id)
            .map(|t| t.snapshot(default_fg, default_bg, ansi, bold_is_bright))
            .or_else(|| {
                self.multiplexer_clients
                    .remote_terminals
                    .get(&id)
                    .map(|rt| rt.to_term_snapshot(default_fg, default_bg))
            })
    }

    /// Apply a terminal event from its background event loop.
    pub(super) fn on_terminal_event(&mut self, id: u64, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::Wakeup => {}
            TermEvent::Title(title) => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.title = title;
                }
            }
            TermEvent::WorkingDirectory(dir) => {
                let p = PathBuf::from(&dir);
                if p.is_dir()
                    && let Some(t) = self.terminals.get_mut(&id)
                {
                    t.cwd = Some(p);
                }
                if self.active_terminal_id() == Some(id) {
                    self.publish_point();
                    self.run_hook_arg("terminal-cwd-hook", &dir);
                }
            }
            TermEvent::ClipboardWrite { selection, text } => {
                let policy = parse_clipboard_policy(
                    cx.global::<crate::settings::Settings>()
                        .terminal_clipboard_policy(),
                );
                if policy != ClipboardPolicy::Deny
                    && (selection.is_empty() || selection.contains('c'))
                    && text.len() <= MAX_OSC52_BYTES
                {
                    self.set_clipboard(&text, cx);
                }
            }
            TermEvent::ClipboardQuery { selection } => {
                let policy = parse_clipboard_policy(
                    cx.global::<crate::settings::Settings>()
                        .terminal_clipboard_policy(),
                );
                if policy == ClipboardPolicy::Allow
                    && let Some(t) = self.terminals.get(&id)
                {
                    let text = cx
                        .read_from_clipboard()
                        .and_then(|i| i.text())
                        .unwrap_or_default();
                    t.respond_clipboard_query(&selection, &text);
                }
            }
            TermEvent::Exit => {
                // Guard against duplicate exit notifications so
                // `terminal-exit-hook` only runs once per terminal.
                if let Some(t) = self.terminals.get_mut(&id)
                    && !t.exited
                {
                    t.exited = true;
                    let name = t.buffer_name.clone();
                    self.echo(format!("Terminal {name} exited"), cx);
                    // Let Scheme react (close the pane, restart, …) — called
                    // with the terminal's buffer name.
                    self.run_hook_arg("terminal-exit-hook", &name);
                }
            }
        }
        self.multiplexer_host_on_terminal_wakeup(id, cx);
        cx.notify();
    }

    // --- OSC 133 semantic prompt navigation & output copy -----------------

    pub(super) fn terminal_prev_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let Some(t) = self.terminals.get(&tid) else {
            return;
        };
        if t.jump_prev_prompt() {
            cx.notify();
        } else {
            self.echo("No earlier prompt", cx);
        }
    }

    pub(super) fn terminal_next_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let Some(t) = self.terminals.get(&tid) else {
            return;
        };
        if t.jump_next_prompt() {
            cx.notify();
        } else {
            self.echo("No later prompt", cx);
        }
    }

    pub(super) fn terminal_copy_last_output(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let output = self
            .terminals
            .get(&tid)
            .and_then(Terminal::last_command_output);
        match output {
            Some(text) if !text.is_empty() => {
                let lines = text.lines().count();
                self.set_clipboard(&text, cx);
                self.echo(format!("Copied last command output ({lines} lines)"), cx);
            }
            Some(_) => self.echo("Last command produced no output", cx),
            None => self.echo("No semantic prompt marks in terminal", cx),
        }
    }

    // --- Scrollback search ------------------------------------------------

    pub(super) fn terminal_search_start(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let Some(t) = self.terminals.get(&tid) else {
            return;
        };
        let saved_display_offset = t.display_offset();
        self.terminal_search = Some(TerminalSearchState {
            term_id: tid,
            query: String::new(),
            case_sensitive: false,
            matches: Vec::new(),
            current: None,
            saved_display_offset,
        });
        self.open_minibuffer("Term search: ", MinibufferPurpose::TerminalSearch, "", cx);
    }

    pub(super) fn terminal_search_update(&mut self, cx: &mut Context<Self>) {
        let query = self
            .minibuffer
            .as_ref()
            .map(|mb| mb.input.clone())
            .unwrap_or_default();
        let Some(st) = self.terminal_search.as_mut() else {
            return;
        };
        let tid = st.term_id;
        st.query = query.clone();
        // Smart-case: uppercase letters in the query switch to case-sensitive matching.
        st.case_sensitive = query.chars().any(char::is_uppercase);
        let Some(t) = self.terminals.get(&tid) else {
            return;
        };
        if query.is_empty() {
            st.matches.clear();
            st.current = None;
            t.set_display_offset(st.saved_display_offset);
            if let Some(mb) = self.minibuffer.as_mut() {
                mb.message = String::new();
            }
            cx.notify();
            return;
        }
        let matches = t.search_matches(&query, st.case_sensitive);
        st.matches = matches;
        if st.matches.is_empty() {
            st.current = None;
            if let Some(mb) = self.minibuffer.as_mut() {
                mb.message = "[No matches]".into();
            }
        } else {
            // Start from the most recent (bottom-most) match in the terminal.
            let idx = st.matches.len() - 1;
            st.current = Some(idx);
            let target_line = st.matches[idx].line;
            t.scroll_to_absolute_line(target_line);
            if let Some(mb) = self.minibuffer.as_mut() {
                mb.message = format!("[{}/{}]", idx + 1, st.matches.len());
            }
        }
        cx.notify();
    }

    pub(super) fn terminal_search_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(st) = self.terminal_search.as_mut() else {
            return;
        };
        if st.matches.is_empty() {
            return;
        }
        let len = st.matches.len() as isize;
        let cur = st.current.unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        st.current = Some(next);
        let target_line = st.matches[next].line;
        let tid = st.term_id;
        if let Some(t) = self.terminals.get(&tid) {
            t.scroll_to_absolute_line(target_line);
        }
        if let Some(mb) = self.minibuffer.as_mut() {
            mb.message = format!("[{}/{}]", next + 1, st.matches.len());
        }
        cx.notify();
    }

    pub(super) fn terminal_search_accept(&mut self, cx: &mut Context<Self>) {
        // Keep scrolled position and highlight until next key input or new search.
        cx.notify();
    }

    pub(super) fn terminal_search_abort(&mut self, cx: &mut Context<Self>) {
        if let Some(st) = self.terminal_search.take()
            && let Some(t) = self.terminals.get(&st.term_id)
        {
            t.set_display_offset(st.saved_display_offset);
        }
        cx.notify();
    }

    /// Expose active scrollback search state for `TerminalElement` highlighting.
    pub fn terminal_search_for(&self, id: u64) -> Option<&TerminalSearchState> {
        self.terminal_search.as_ref().filter(|s| s.term_id == id)
    }

    // --- Hyperlink / URL / file:line hover & click ------------------------

    pub(super) fn terminal_mouse_move(
        &mut self,
        pos: Point<Pixels>,
        link_mod: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.pane_at_position(pos) else {
            if self.terminal_hover.take().is_some() {
                cx.notify();
            }
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            if self.terminal_hover.take().is_some() {
                cx.notify();
            }
            return false;
        };
        let next = if link_mod
            && let Some((row, col, _)) = self.terminal_cell_at(tid, pos)
            && let Some(t) = self.terminals.get(&tid)
        {
            let fallback = PathBuf::from(&self.process_cwd);
            t.link_at_viewport(row, col, &fallback)
                .map(|(target, start_col, end_col)| TerminalHoverLink {
                    term_id: tid,
                    row,
                    start_col,
                    end_col,
                    target,
                })
        } else {
            None
        };
        let changed = match (&self.terminal_hover, &next) {
            (None, None) => false,
            (Some(a), Some(b)) => {
                a.term_id != b.term_id
                    || a.row != b.row
                    || a.start_col != b.start_col
                    || a.end_col != b.end_col
                    || a.target != b.target
            }
            _ => true,
        };
        if changed {
            if let Some(h) = &next {
                let label = match &h.target {
                    TermLinkTarget::Url(u) => format!("Open URL: {u}"),
                    TermLinkTarget::File { path, line, col } => match (line, col) {
                        (Some(l), Some(c)) => format!("Open {}:{l}:{c}", path.display()),
                        (Some(l), None) => format!("Open {}:{l}", path.display()),
                        _ => format!("Open {}", path.display()),
                    },
                };
                self.echo(label, cx);
            }
            self.terminal_hover = next;
            cx.notify();
        }
        true
    }

    pub(super) fn terminal_link_click(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            return false;
        };
        let Some((row, col, _)) = self.terminal_cell_at(tid, pos) else {
            return false;
        };
        let fallback = PathBuf::from(&self.process_cwd);
        let Some((target, _, _)) = self
            .terminals
            .get(&tid)
            .and_then(|t| t.link_at_viewport(row, col, &fallback))
        else {
            return false;
        };
        match target {
            TermLinkTarget::Url(url) => {
                if let Err(e) = crate::update::open_url(&url) {
                    self.echo(format!("Failed to open URL: {e}"), cx);
                } else {
                    self.echo(format!("Opened {url}"), cx);
                }
            }
            TermLinkTarget::File { path, line, col } => {
                self.open_file_at(path, line, col, cx);
            }
        }
        true
    }

    /// Open `path` in the editor and jump to 1-based `(line, col)` once loaded.
    pub(super) fn open_file_at(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        col: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let canonical = crate::remote::canonical(&path).unwrap_or(path);
        if let Some(l) = line {
            super::server::set_pending_goto(&canonical, l, col);
        }
        let path_str = canonical.to_string_lossy().into_owned();
        self.find_file(&path_str, cx);
        // If the buffer was already open, `find_file` switched synchronously and
        // didn't go through `open_file`, so consume & apply the goto right now.
        if let Some(goto) = super::server::take_server_goto(&canonical) {
            if self.active.path.as_deref().is_some_and(|p| {
                super::buffers::file_identity(p) == super::buffers::file_identity(&canonical)
            }) {
                self.goto_line_column(goto, cx);
            } else {
                // Async load is still in flight; put it back for `open_file`.
                super::server::set_pending_goto(&canonical, goto.0, goto.1);
            }
        }
    }

    /// Expose hovered link span for `TerminalElement` underline + pointer cursor.
    pub fn terminal_hover_for(&self, id: u64) -> Option<&TerminalHoverLink> {
        self.terminal_hover.as_ref().filter(|h| h.term_id == id)
    }

    /// Drain evicted Kitty Graphics [`RenderImage`] handles so `TerminalElement::paint`
    /// can drop them from GPUI's GPU sprite atlas.
    pub fn drain_retired_terminal_images(&mut self, id: u64) -> Vec<Arc<RenderImage>> {
        let mut out = std::mem::take(&mut self.retired_term_images);
        if let Some(t) = self.terminals.get(&id) {
            out.extend(t.drain_retired_images());
        }
        out
    }

    /// Drain Kitty Graphics [`RenderImage`] handles left behind by closed terminals
    /// so non-terminal frames can still release their GPU atlas entries.
    pub fn drain_orphan_retired_terminal_images(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.retired_term_images)
    }
}

/// Escape a filesystem path for insertion into a terminal command line or TUI.
///
/// Ordinary paths without whitespace or shell metacharacters pass through
/// untouched; on Unix, special characters are backslash-escaped (matching
/// Terminal.app, iTerm2, and Ghostty), falling back to single-quoting if the
/// path contains CR/LF.
pub(in crate::editor) fn shell_escape_terminal_path(path: &str) -> String {
    #[cfg(windows)]
    {
        if path.is_empty() {
            return "\"\"".to_string();
        }
        if path.chars().any(|c| {
            c.is_whitespace() || matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"')
        }) {
            format!("\"{}\"", path.replace('"', "\\\""))
        } else {
            path.to_string()
        }
    }
    #[cfg(not(windows))]
    {
        if path.is_empty() {
            return "''".to_string();
        }
        if path.contains(['\n', '\r']) {
            return format!("'{}'", path.replace('\'', "'\\''"));
        }
        let mut out = String::with_capacity(path.len());
        for ch in path.chars() {
            if matches!(
                ch,
                ' ' | '\t'
                    | '\\'
                    | '\''
                    | '"'
                    | '`'
                    | '$'
                    | '&'
                    | ';'
                    | '|'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '*'
                    | '?'
                    | '#'
                    | '!'
                    | '~'
                    | '='
            ) {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    }
}

/// Format one or more dropped filesystem paths for pasting into a terminal.
pub(in crate::editor) fn format_terminal_drop_paths(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| shell_escape_terminal_path(p))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod drop_path_tests {
    use super::*;

    #[test]
    fn formats_ordinary_and_special_terminal_drop_paths() {
        assert_eq!(
            shell_escape_terminal_path("/Users/dev/Desktop/photo.png"),
            "/Users/dev/Desktop/photo.png"
        );
        #[cfg(not(windows))]
        {
            assert_eq!(
                shell_escape_terminal_path("/Users/dev/My Files/shot (1).png"),
                r"/Users/dev/My\ Files/shot\ \(1\).png"
            );
            assert_eq!(
                shell_escape_terminal_path("/tmp/it's $100.txt"),
                r"/tmp/it\'s\ \$100.txt"
            );
            assert_eq!(shell_escape_terminal_path(""), "''");
            assert_eq!(
                shell_escape_terminal_path("/tmp/line1\nline2.txt"),
                "'/tmp/line1\nline2.txt'"
            );
            assert_eq!(
                format_terminal_drop_paths(&["/tmp/a.png".into(), "/tmp/my file.png".into(),]),
                r"/tmp/a.png /tmp/my\ file.png"
            );
        }
    }
}
