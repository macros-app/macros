//! Embedded terminals for [`Editor`], extracted from the editor module for size.
//! These methods extend the same `Editor` type via an additional
//! `impl` block; cross-module entry points are `pub(super)`.

use std::sync::Arc;

use gpui::{Context, Pixels, Point, RenderImage};

use crate::multiplexer::term_wire::rustty_modes_from_wire;
use crate::terminal::{
    Side, TermEvent, TermLinkTarget, Terminal, TerminalLaunchConfig, parse_clipboard_policy,
};
use rustty::{
    ClipboardPolicy, InputEncoder, KeyEvent, KeyModifiers, KittyKeyboardFlags,
    MouseButton as TermMouseButton, MouseEventKind as TermMouseEventKind, MouseTrackingMode,
    SearchMatch, TerminalKey, TerminalModes,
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
        _ => {
            if let Some(num) = key.strip_prefix('f').and_then(|s| s.parse::<u8>().ok())
                && (1..=35).contains(&num)
            {
                return Some((TerminalKey::F(num), KeyModifiers::EMPTY));
            }
            return None;
        }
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
        let mut ev = KeyEvent::new(TerminalKey::Char(ch), mods);
        if m.shift {
            if let Some(shifted) = ks
                .key_char
                .as_deref()
                .and_then(|t| (t.chars().count() == 1).then(|| t.chars().next()).flatten())
                .filter(|&c| c != ch)
            {
                ev.shifted_key = Some(shifted);
            } else if ch.is_ascii_lowercase() {
                ev.shifted_key = Some(ch.to_ascii_uppercase());
            }
        }
        return Some(ev);
    }

    let key_single = (key.chars().count() == 1)
        .then(|| key.chars().next())
        .flatten();
    let text = ks
        .key_char
        .clone()
        .filter(|t| !t.is_empty())
        .or_else(|| key_single.map(|c| c.to_string()))?;
    let text_ch = text.chars().next()?;
    let (base_ch, shifted_key) = if m.shift
        && let Some(unshifted) = key_single
        && unshifted != text_ch
    {
        (unshifted, Some(text_ch))
    } else {
        (text_ch, None)
    };
    let mut ev = KeyEvent::new(TerminalKey::Char(base_ch), mods);
    ev.text = Some(text);
    ev.shifted_key = shifted_key;
    Some(ev)
}

impl Editor {
    // --- Embedded terminal ------------------------------------------------

    /// Spawn a terminal (`make-terminal`): start the PTY/shell and show it in a
    /// read-only `term-mode` buffer. When `name` is empty, the buffer is
    /// auto-named after the active AI agent / shell + running or last command
    /// (uniquified with `<2>`, `<3>`, …) and updates dynamically. When `name` is
    /// non-empty, an existing terminal buffer of that name is reused and its
    /// explicit name is preserved.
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
        let auto_named = name.trim().is_empty();
        if !auto_named && self.terminals.values().any(|t| t.buffer_name == name) {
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

        let mut launch =
            TerminalLaunchConfig::from_settings(cx.global::<crate::settings::Settings>());
        launch.tab_group_id = self.active_tab_group_id();

        match Terminal::new(
            id,
            if auto_named {
                String::new()
            } else {
                name.clone()
            },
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
            Ok(mut terminal) => {
                let resolved_name = if auto_named {
                    let desired = terminal.desired_name();
                    let unique = self.unique_terminal_buffer_name(&desired, None);
                    terminal.buffer_name = unique.clone();
                    unique
                } else {
                    name
                };
                let is_dark =
                    crate::glass::is_dark(cx.global::<crate::theme::Theme>().background());
                terminal.notify_color_scheme(is_dark);
                self.last_terminal_is_dark = Some(is_dark);
                self.terminals.insert(id, terminal);
                // A read-only special buffer drives input routing and the mode
                // line; its rope text is unused (the grid is rendered directly).
                self.render_buffer(
                    resolved_name,
                    "term".to_string(),
                    String::new(),
                    Vec::new(),
                    cx,
                );
            }
            Err(e) => self.echo(format!("make-terminal: {e}"), cx),
        }
    }

    /// Pick a unique buffer name for an auto-named terminal without colliding
    /// with any existing buffer or terminal.
    pub(super) fn unique_terminal_buffer_name(
        &self,
        desired: &str,
        current: Option<&str>,
    ) -> String {
        crate::terminal_name::unique_terminal_name(desired, current, |candidate| {
            self.doc_by_name(candidate).is_some()
                || self.terminals.values().any(|t| t.buffer_name == candidate)
        })
    }

    /// Rename terminal `term_id`'s buffer (whether active or inactive), keeping
    /// panes, processes, Scheme buffer snapshots, and multiplexer clients in sync.
    pub(super) fn rename_terminal_buffer(&mut self, term_id: u64, new_name: String) -> bool {
        let Some(old_name) = self.terminals.get(&term_id).map(|t| t.buffer_name.clone()) else {
            return false;
        };
        if old_name == new_name {
            return false;
        }
        let (buf_id, is_active) = if self.active.name == old_name {
            self.active.name = new_name.clone();
            (Some(self.active.id), true)
        } else if let Some(doc) = self.inactive.iter_mut().find(|d| d.name == old_name) {
            doc.name = new_name.clone();
            (Some(doc.id), false)
        } else {
            (None, false)
        };
        if let Some(t) = self.terminals.get_mut(&term_id) {
            t.buffer_name = new_name.clone();
        }
        self.rename_pane_buffers(&old_name, &new_name);
        self.rename_process_buffers(&old_name, &new_name);
        if self.render_redirect.as_deref() == Some(old_name.as_str()) {
            self.render_redirect = Some(new_name.clone());
        }
        if self.special_select.as_deref() == Some(old_name.as_str()) {
            self.special_select = Some(new_name);
        }
        self.sync_buffers();
        if is_active {
            self.publish_point();
        }
        if let Some(id) = buf_id {
            self.multiplexer_host_on_buffer_updated(id);
        }
        true
    }

    /// Recompute and apply the dynamic buffer name for terminal `id` when
    /// `auto_rename` is enabled.
    pub(super) fn maybe_auto_rename_terminal(&mut self, id: u64) {
        let Some((current, desired)) = self.terminals.get(&id).and_then(|t| {
            t.auto_rename
                .then(|| (t.buffer_name.clone(), t.desired_name()))
        }) else {
            return;
        };
        let target = self.unique_terminal_buffer_name(&desired, Some(&current));
        if target != current {
            self.rename_terminal_buffer(id, target);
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
        self.terminal_input_with_origin(id, bytes, false, cx);
    }

    pub(super) fn terminal_input_remote(
        &mut self,
        id: u64,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        self.terminal_input_with_origin(id, bytes, true, cx);
    }

    fn terminal_input_with_origin(
        &mut self,
        id: u64,
        bytes: Vec<u8>,
        from_remote: bool,
        cx: &mut Context<Self>,
    ) {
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
        if self.terminals.contains_key(&id) {
            if !from_remote {
                self.multiplexer_host_on_local_term_interaction(id, cx);
            }
            let Some(t) = self.terminals.get_mut(&id) else {
                return;
            };
            t.selection_clear(); // typing dismisses any mouse selection
            t.scroll_to_bottom();
            let agent_cmd_changed = t.record_input_bytes(&bytes);
            t.reset_wire_notification_latch();
            let buf_name = t.buffer_name.clone();
            t.input(bytes);
            let app_active = self.is_app_active(cx);
            if let Some(doc) = self.doc_mut(&buf_name) {
                if !from_remote {
                    doc.banner_sent_since_focus = false;
                } else if !app_active {
                    // User is actively driving this terminal from a remote client
                    // (e.g. iOS); keep macOS desktop banners quiet until desktop refocuses.
                    doc.banner_sent_since_focus = true;
                }
            }
            if agent_cmd_changed {
                self.maybe_auto_rename_terminal(id);
            }
            self.sync_terminal_activity_timer(id, cx);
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
        } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get(&id) {
            let (modes, kitty) = rustty_modes_from_wire(rt.snapshot.modes);
            InputEncoder::encode_key(event, &modes, kitty)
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
        } else if self.multiplexer_client_scroll_term(id, delta, cx) {
            cx.notify();
        }
    }

    /// Active mouse tracking mode for terminal `id` (local or remote).
    pub(super) fn terminal_mouse_tracking_mode(&self, id: u64) -> MouseTrackingMode {
        if let Some(t) = self.terminals.get(&id) {
            if t.exited {
                return MouseTrackingMode::None;
            }
            t.input_modes().0.mouse_tracking
        } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get(&id) {
            if rt.exited {
                return MouseTrackingMode::None;
            }
            rustty_modes_from_wire(rt.snapshot.modes).0.mouse_tracking
        } else {
            MouseTrackingMode::None
        }
    }

    fn gpui_mods_to_term(mods: &gpui::Modifiers) -> KeyModifiers {
        let mut out = KeyModifiers::EMPTY;
        if mods.shift {
            out |= KeyModifiers::SHIFT;
        }
        if mods.alt {
            out |= KeyModifiers::ALT;
        }
        if mods.control {
            out |= KeyModifiers::CONTROL;
        }
        if mods.platform {
            out |= KeyModifiers::SUPER;
        }
        out
    }

    fn gpui_button_to_term(btn: gpui::MouseButton) -> Option<TermMouseButton> {
        match btn {
            gpui::MouseButton::Left => Some(TermMouseButton::Left),
            gpui::MouseButton::Middle => Some(TermMouseButton::Middle),
            gpui::MouseButton::Right => Some(TermMouseButton::Right),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn terminal_send_mouse_event(
        &mut self,
        id: u64,
        button: TermMouseButton,
        kind: TermMouseEventKind,
        col: usize,
        row: usize,
        pixel_x: usize,
        pixel_y: usize,
        modifiers: KeyModifiers,
    ) {
        if let Some(t) = self.terminals.get_mut(&id) {
            if !t.exited {
                t.record_local_interaction();
                t.send_mouse_pixels(button, kind, col, row, pixel_x, pixel_y, modifiers);
            }
        } else {
            self.multiplexer_client_send_term_mouse(id, button, kind, col, row, modifiers);
        }
    }

    /// Forward a pointer press to a terminal with mouse tracking enabled (unless
    /// Shift is held to force host text selection). Returns `true` if handled.
    pub(super) fn terminal_mouse_down(
        &mut self,
        pos: Point<Pixels>,
        button: gpui::MouseButton,
        mods: &gpui::Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        if mods.shift {
            return false;
        }
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            return false;
        };
        if self.terminals.contains_key(&tid) {
            self.multiplexer_host_on_local_term_interaction(tid, cx);
        }
        if self.terminal_mouse_tracking_mode(tid) == MouseTrackingMode::None {
            return false;
        }
        if pane != self.selected_pane {
            self.select_pane(pane, cx);
        }
        let Some(btn) = Self::gpui_button_to_term(button) else {
            return true;
        };
        if let Some((row, col, _, px_x, px_y)) = self.terminal_cell_and_pixel_at(tid, pos) {
            self.terminal_send_mouse_event(
                tid,
                btn,
                TermMouseEventKind::Press,
                col,
                row,
                px_x,
                px_y,
                Self::gpui_mods_to_term(mods),
            );
            self.terminal_mouse_button = Some((tid, btn));
        }
        true
    }

    /// Forward pointer motion to a terminal with `ButtonEvent` (1002) or
    /// `AnyEvent` (1003) mouse tracking active. Returns `true` if forwarded.
    pub(super) fn terminal_mouse_move_tracking(
        &mut self,
        pos: Point<Pixels>,
        mods: &gpui::Modifiers,
    ) -> bool {
        if mods.shift {
            return false;
        }
        if let Some((tid, btn)) = self.terminal_mouse_button {
            let mode = self.terminal_mouse_tracking_mode(tid);
            if matches!(
                mode,
                MouseTrackingMode::ButtonEvent | MouseTrackingMode::AnyEvent
            ) && let Some((row, col, _, px_x, px_y)) = self.terminal_cell_and_pixel_at(tid, pos)
            {
                self.terminal_send_mouse_event(
                    tid,
                    btn,
                    TermMouseEventKind::Move,
                    col,
                    row,
                    px_x,
                    px_y,
                    Self::gpui_mods_to_term(mods),
                );
            }
            return true;
        }
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            return false;
        };
        if self.terminal_mouse_tracking_mode(tid) == MouseTrackingMode::AnyEvent
            && let Some((row, col, _, px_x, px_y)) = self.terminal_cell_and_pixel_at(tid, pos)
        {
            self.terminal_send_mouse_event(
                tid,
                TermMouseButton::Release,
                TermMouseEventKind::Move,
                col,
                row,
                px_x,
                px_y,
                Self::gpui_mods_to_term(mods),
            );
            return true;
        }
        false
    }

    /// Forward pointer release to a terminal whose mouse press was tracked.
    pub(super) fn terminal_mouse_up(&mut self, pos: Point<Pixels>, mods: &gpui::Modifiers) -> bool {
        let Some((tid, btn)) = self.terminal_mouse_button.take() else {
            return false;
        };
        if let Some((row, col, _, px_x, px_y)) = self.terminal_cell_and_pixel_at(tid, pos) {
            self.terminal_send_mouse_event(
                tid,
                btn,
                TermMouseEventKind::Release,
                col,
                row,
                px_x,
                px_y,
                Self::gpui_mods_to_term(mods),
            );
        }
        true
    }

    /// Forward wheel scrolling to a terminal with mouse tracking or Mode 1007
    /// alternate-scroll active (unless Shift is held to force local scrollback).
    pub(super) fn terminal_mouse_wheel(
        &mut self,
        tid: u64,
        pos: Point<Pixels>,
        lines: i32,
        mods: &gpui::Modifiers,
    ) -> bool {
        if mods.shift || lines == 0 {
            return false;
        }
        if self.terminal_mouse_tracking_mode(tid) == MouseTrackingMode::None {
            if let Some(t) = self.terminals.get_mut(&tid) {
                if !t.exited && t.send_alternate_scroll(lines) {
                    t.record_local_interaction();
                    return true;
                }
            } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get(&tid)
                && !rt.exited
            {
                let (modes, _) = rustty_modes_from_wire(rt.snapshot.modes);
                let bytes = InputEncoder::encode_alternate_scroll(lines, &modes);
                if !bytes.is_empty() {
                    self.multiplexer_client_send_term_input(tid, bytes);
                    return true;
                }
            }
            return false;
        }
        let Some((row, col, _, px_x, px_y)) = self.terminal_cell_and_pixel_at(tid, pos) else {
            return true;
        };
        let btn = if lines > 0 {
            TermMouseButton::WheelUp
        } else {
            TermMouseButton::WheelDown
        };
        let term_mods = Self::gpui_mods_to_term(mods);
        let steps = lines.unsigned_abs().clamp(1, 5);
        for _ in 0..steps {
            self.terminal_send_mouse_event(
                tid,
                btn,
                TermMouseEventKind::Press,
                col,
                row,
                px_x,
                px_y,
                term_mods,
            );
        }
        true
    }

    /// Push dark/light appearance updates (`DECSET 2031`) to every live embedded
    /// terminal whenever the active Macros theme flips between dark and light.
    pub(super) fn sync_terminal_color_scheme(&mut self, cx: &gpui::App) {
        let is_dark = crate::glass::is_dark(cx.global::<crate::theme::Theme>().background());
        if self.last_terminal_is_dark == Some(is_dark) {
            return;
        }
        self.last_terminal_is_dark = Some(is_dark);
        for t in self.terminals.values() {
            if !t.exited {
                t.notify_color_scheme(is_dark);
            }
        }
    }

    /// Synchronize Mode 1004 focus reporting (`CSI I` / `CSI O`) whenever the
    /// active buffer, pane, or OS window focus changes.
    pub(super) fn sync_terminal_focus(&mut self) {
        let now_focused = if self.blink.window_active {
            self.active_running_terminal_id()
        } else {
            None
        };
        if self.last_focused_terminal == now_focused {
            return;
        }
        if let Some(prev) = self.last_focused_terminal {
            if let Some(t) = self.terminals.get_mut(&prev) {
                if !t.exited {
                    t.record_local_interaction();
                    t.send_focus(false);
                }
            } else {
                self.multiplexer_client_send_term_focus(prev, false);
            }
        }
        if let Some(next) = now_focused {
            if let Some(t) = self.terminals.get_mut(&next) {
                if !t.exited {
                    t.record_local_interaction();
                    t.send_focus(true);
                }
            } else {
                self.multiplexer_client_send_term_focus(next, true);
            }
        }
        self.last_focused_terminal = now_focused;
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

    /// Map a window position to `(row, col, side, pixel_x, pixel_y)` in terminal `id`,
    /// clamped to the grid and viewport pixel bounds. `None` if geometry isn't known yet.
    pub(super) fn terminal_cell_and_pixel_at(
        &self,
        id: u64,
        pos: Point<Pixels>,
    ) -> Option<(usize, usize, Side, usize, usize)> {
        let g = self.terminal_geom.get(&id)?;
        let cw = f32::from(g.cell_w).max(1.0);
        let ch = f32::from(g.cell_h).max(1.0);
        let raw_px_x = (f32::from(pos.x) - f32::from(g.origin.x)).max(0.0);
        let raw_px_y = (f32::from(pos.y) - f32::from(g.origin.y)).max(0.0);
        let max_px_x = (g.cols.saturating_mul(usize::from(g.cell_w))).saturating_sub(1);
        let max_px_y = (g.rows.saturating_mul(usize::from(g.cell_h))).saturating_sub(1);
        let px_x = (raw_px_x.floor() as usize).min(max_px_x);
        let px_y = (raw_px_y.floor() as usize).min(max_px_y);
        let relx = raw_px_x / cw;
        let rely = raw_px_y / ch;
        let col = (relx.floor() as usize).min(g.cols.saturating_sub(1));
        let row = (rely.floor() as usize).min(g.rows.saturating_sub(1));
        let side = if relx - relx.floor() >= 0.5 {
            Side::Right
        } else {
            Side::Left
        };
        Some((row, col, side, px_x, px_y))
    }

    /// Map a window position to a `(row, col, right_half)` cell in terminal `id`,
    /// clamped to the grid. `None` if the geometry isn't known yet.
    pub(super) fn terminal_cell_at(
        &self,
        id: u64,
        pos: Point<Pixels>,
    ) -> Option<(usize, usize, Side)> {
        let (row, col, side, _, _) = self.terminal_cell_and_pixel_at(id, pos)?;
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
        if let Some((row, col, side)) = self.terminal_cell_at(tid, pos) {
            if let Some(t) = self.terminals.get(&tid) {
                t.selection_start(row, col, side);
                self.terminal_drag = Some(tid);
                self.terminal_click_origin = Some((tid, row, col));
                cx.notify();
            } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&tid) {
                rt.selection_start(row, col, side);
                self.terminal_drag = Some(tid);
                self.terminal_click_origin = None;
                cx.notify();
            }
        }
        true
    }

    /// Finish a terminal drag or handle a plain click inside the active shell
    /// prompt's editable input region (`OSC 133;B` click-to-reposition cursor).
    pub(super) fn terminal_selection_end(
        &mut self,
        pos: Point<Pixels>,
        mods: &gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.terminal_drag = None;
        let Some((tid, start_row, start_col)) = self.terminal_click_origin.take() else {
            return;
        };
        if mods.shift || mods.control || mods.alt || mods.platform {
            return;
        }
        if !cx
            .global::<crate::settings::Settings>()
            .terminal_click_to_move_cursor()
        {
            return;
        }
        let Some((end_row, end_col, _)) = self.terminal_cell_at(tid, pos) else {
            return;
        };
        if end_row != start_row || end_col != start_col {
            return;
        }
        let delta = {
            let Some(t) = self.terminals.get(&tid) else {
                return;
            };
            if t.selection_text().is_some() {
                return;
            }
            let Some(delta) = t.prompt_input_column_delta(end_row, end_col) else {
                return;
            };
            if delta == 0 {
                return;
            }
            t.selection_clear();
            delta
        };
        let key = if delta > 0 {
            TerminalKey::Right
        } else {
            TerminalKey::Left
        };
        let steps = delta.unsigned_abs().min(512);
        let ev = KeyEvent::new(key, KeyModifiers::EMPTY);
        let mut bytes = Vec::new();
        if let Some(t) = self.terminals.get(&tid) {
            let unit = t.encode_key(&ev);
            bytes.reserve(unit.len() * steps);
            for _ in 0..steps {
                bytes.extend_from_slice(&unit);
            }
        }
        if !bytes.is_empty() {
            self.terminal_input(tid, bytes, cx);
        }
    }

    /// Extend the active terminal selection to `pos` while dragging.
    pub(super) fn terminal_selection_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(tid) = self.terminal_drag else {
            return;
        };
        if let Some((row, col, side)) = self.terminal_cell_at(tid, pos) {
            if let Some(t) = self.terminals.get(&tid) {
                t.selection_update(row, col, side);
                cx.notify();
            } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&tid) {
                rt.selection_update(row, col, side);
                cx.notify();
            }
        }
    }

    /// Copy the active terminal's selection to the system clipboard. Returns
    /// whether a terminal was active (so the caller skips the buffer copy path).
    pub(super) fn terminal_copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.active_terminal_id() else {
            return false;
        };
        let selected = self
            .terminals
            .get(&tid)
            .and_then(|t| t.selection_text())
            .or_else(|| {
                self.multiplexer_clients
                    .remote_terminals
                    .get(&tid)
                    .and_then(|rt| rt.selection_text())
            });
        match selected {
            Some(text) => {
                self.set_clipboard(&text, cx);
                if let Some(t) = self.terminals.get(&tid) {
                    t.selection_clear();
                } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get_mut(&tid) {
                    rt.selection_clear();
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
        self.terminal_paste_text_with_origin(id, text, false, cx)
    }

    pub(super) fn terminal_paste_text_remote(
        &mut self,
        id: u64,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.terminal_paste_text_with_origin(id, text, true, cx)
    }

    fn terminal_paste_text_with_origin(
        &mut self,
        id: u64,
        text: &str,
        from_remote: bool,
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
        if self.terminals.contains_key(&id) {
            if !from_remote {
                self.multiplexer_host_on_local_term_interaction(id, cx);
            }
            let Some(t) = self.terminals.get_mut(&id) else {
                return false;
            };
            t.selection_clear();
            t.scroll_to_bottom();
            t.record_paste_text(text);
            t.reset_wire_notification_latch();
            let buf_name = t.buffer_name.clone();
            t.paste(text);
            let app_active = self.is_app_active(cx);
            if let Some(doc) = self.doc_mut(&buf_name) {
                if !from_remote {
                    doc.banner_sent_since_focus = false;
                } else if !app_active {
                    doc.banner_sent_since_focus = true;
                }
            }
            cx.notify();
            true
        } else if self.multiplexer_client_send_term_paste(id, text.to_string()) {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Paste the system clipboard into the active terminal. Handles text,
    /// Finder-copied file paths (`ClipboardEntry::ExternalPaths`), and
    /// clipboard screenshots/images (`ClipboardEntry::Image`) for both local
    /// and multiplexed remote terminals. Returns whether a terminal was active.
    pub(super) fn terminal_paste(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tid) = self.active_running_terminal_id() else {
            return false;
        };
        let Some(item) = cx.read_from_clipboard() else {
            return true;
        };

        // 1. Plain text entries first.
        let mut text = String::new();
        let mut ext_paths: Vec<PathBuf> = Vec::new();
        let mut pasted_image: Option<(gpui::ImageFormat, Vec<u8>)> = None;
        for entry in item.entries {
            match entry {
                gpui::ClipboardEntry::String(s) => text.push_str(&s.text),
                gpui::ClipboardEntry::ExternalPaths(p) => {
                    ext_paths.extend(p.paths().iter().cloned())
                }
                gpui::ClipboardEntry::Image(img)
                    if pasted_image.is_none() && !img.bytes.is_empty() =>
                {
                    pasted_image = Some((img.format, img.bytes));
                }
                _ => {}
            }
        }
        if !text.is_empty() {
            self.terminal_paste_text(tid, &text, cx);
            return true;
        }
        if !ext_paths.is_empty() {
            self.terminal_drop_files(tid, &ext_paths, cx);
            return true;
        }
        if let Some((fmt, bytes)) = pasted_image {
            self.terminal_paste_image(tid, fmt, bytes, cx);
        }
        true
    }

    /// Stage a clipboard image (e.g., screenshot) and paste its path into
    /// terminal `tid` — locally via private cache file, or remotely via
    /// `POST /v1/uploads`.
    pub(in crate::editor) fn terminal_paste_image(
        &mut self,
        tid: u64,
        format: gpui::ImageFormat,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let ext = match format {
            gpui::ImageFormat::Png => "png",
            gpui::ImageFormat::Jpeg => "jpg",
            gpui::ImageFormat::Webp => "webp",
            gpui::ImageFormat::Gif => "gif",
            gpui::ImageFormat::Svg => "svg",
            gpui::ImageFormat::Bmp => "bmp",
            gpui::ImageFormat::Tiff => "tiff",
            gpui::ImageFormat::Ico => "ico",
            gpui::ImageFormat::Pnm => "pnm",
        };
        let nonce =
            crate::multiplexer::random_hex(8).unwrap_or_else(|_| format!("{}", std::process::id()));
        let filename = format!("clipboard-{nonce}.{ext}");

        if self.terminals.get(&tid).is_some_and(|t| !t.exited) {
            let dir = crate::multiplexer::multiplexer_cache_dir().join("clipboard");
            let target = dir.join(&filename);
            match crate::multiplexer::write_bytes_atomic_private(&target, &bytes) {
                Ok(()) => {
                    let final_path = std::fs::canonicalize(&target).unwrap_or(target);
                    let formatted = shell_escape_terminal_path(&final_path.to_string_lossy());
                    self.terminal_paste_text(tid, &formatted, cx);
                }
                Err(e) => self.echo(format!("Failed to stage clipboard image: {e}"), cx),
            }
        } else if self
            .multiplexer_clients
            .remote_terminals
            .get(&tid)
            .is_some_and(|rt| !rt.exited)
        {
            self.multiplexer_client_upload_bytes_and_paste(tid, filename, bytes, cx);
        }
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
    /// frame); a no-op when the size is unchanged or a remote multiplexer client
    /// currently owns the PTY dimensions under the active resize policy.
    /// Returns `true` when the local terminal was actually resized.
    pub fn terminal_resize_fit(
        &mut self,
        id: u64,
        cols: usize,
        rows: usize,
        cell_w: u16,
        cell_h: u16,
    ) -> bool {
        if self.terminals.contains_key(&id) {
            if self.multiplexer_host.is_some() {
                return self.multiplexer_host_on_local_term_fit(id, cols, rows, cell_w, cell_h);
            }
            if let Some(t) = self.terminals.get_mut(&id) {
                let before = t.size();
                t.resize(cols, rows, cell_w, cell_h);
                return t.size() != before;
            }
        } else if self.multiplexer_clients.remote_terminals.contains_key(&id) {
            self.multiplexer_client_send_term_resize(id, cols, rows);
        }
        false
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
                    .map(|rt| {
                        rt.to_term_snapshot(
                            default_fg,
                            default_bg,
                            ansi,
                            bold_is_bright,
                            &self.image_cache,
                        )
                    })
            })
    }

    /// Whether any Macros window (this editor, another workspace window,
    /// Settings, About, …) currently has OS focus.
    pub(super) fn is_app_active(&self, cx: &gpui::App) -> bool {
        self.blink.window_active
            || cx
                .active_window()
                .is_some_and(|active| Some(active) != self.window_handle)
    }

    /// Mark `buffer_name` as having an unread completion when it is not
    /// currently focused, and send an OS notification banner (without any
    /// Dock/taskbar bounce) when Macros itself is unfocused.
    #[cfg(test)]
    pub(super) fn on_buffer_processing_finished(
        &mut self,
        buffer_name: &str,
        cx: &mut Context<Self>,
    ) {
        self.on_buffer_processing_finished_with_options(buffer_name, None, true, None, cx);
    }

    pub(super) fn on_buffer_processing_finished_with_options(
        &mut self,
        buffer_name: &str,
        custom_body: Option<String>,
        allow_os_banner: bool,
        wire_notif: Option<super::multiplexer_host::TermNotificationPayload>,
        cx: &mut Context<Self>,
    ) {
        let window_active = self.blink.window_active;
        if window_active && self.active.name == buffer_name {
            if let Some(payload) = wire_notif {
                self.multiplexer_host_on_term_notification(buffer_name, payload);
            } else {
                self.multiplexer_host_sync_buffer_summary(buffer_name);
            }
            return;
        }
        let app_active = self.is_app_active(cx);
        let Some(doc) = self.doc_mut(buffer_name) else {
            return;
        };
        let newly_unread = !doc.has_unread_completion;
        let already_notified = doc.banner_sent_since_focus;
        doc.has_unread_completion = true;
        let display_name = doc
            .remote
            .as_deref()
            .map_or(doc.name.as_str(), |r| r.remote_name.as_str())
            .to_string();
        if allow_os_banner
            && newly_unread
            && !already_notified
            && !app_active
            && cx.global::<crate::settings::Settings>().notify_on_finish()
        {
            doc.banner_sent_since_focus = true;
            let body = custom_body
                .clone()
                .unwrap_or_else(|| format!("{display_name} finished"));
            crate::notify::send_completion_banner(cx, buffer_name, crate::notify::APP_NAME, &body);
        }
        if let Some(mut payload) = wire_notif {
            if payload.title.is_empty() {
                payload.title = display_name.clone();
            }
            if payload.body.is_empty() && !payload.bell {
                payload.body = custom_body.unwrap_or_else(|| format!("{display_name} finished"));
            }
            self.multiplexer_host_on_term_notification(buffer_name, payload);
        } else {
            self.multiplexer_host_sync_buffer_summary(buffer_name);
        }
        cx.notify();
    }

    /// Observe any running-state transition on terminal `id`:
    /// - idle → running clears any stale unread completion dot on its buffer;
    /// - running → idle marks an unread completion (and fires an OS banner /
    ///   multiplexer `TermNotification` when actionable). Normal shell commands
    ///   require a known duration meeting `terminal-notify-min-seconds` and
    ///   exclude interactive TUIs; AI agents only fire alerts on explicit
    ///   completion signals (`OSC 9;4`, title spinner/idle marker, or `BEL`)
    ///   and defer to `OSC 99` when the agent emits its own banners.
    fn reconcile_terminal_activity(&mut self, id: u64, from_bell: bool, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        let min_secs = cx
            .global::<crate::settings::Settings>()
            .terminal_notify_min_seconds();
        let (
            buf_name,
            transition,
            exited,
            is_agent,
            explicit_completion,
            agent_uses_osc99,
            wire_notified,
            cmd,
            exit_code,
            duration,
        ) = {
            let Some(t) = self.terminals.get_mut(&id) else {
                return;
            };
            let tr = t.poll_running_transition_with_elapsed(now);
            let is_agent = t.active_agent().is_some();
            let explicit = if is_agent && matches!(tr, Some((false, _))) {
                t.take_agent_explicit_completion()
            } else {
                false
            };
            (
                t.buffer_name.clone(),
                tr,
                t.exited,
                is_agent,
                explicit,
                t.agent_uses_osc99(),
                t.wire_notified_since_input(),
                t.last_command.clone(),
                t.last_command_exit_code,
                t.last_command_duration,
            )
        };
        match transition {
            Some((true, _)) => {
                let app_active = self.is_app_active(cx);
                let was_unread = self
                    .doc_mut(&buf_name)
                    .is_some_and(|doc| std::mem::replace(&mut doc.has_unread_completion, false));
                if was_unread && app_active {
                    crate::notify::dismiss_completion_banner(cx, &buf_name);
                }
                self.multiplexer_host_sync_buffer_summary(&buf_name);
            }
            Some((false, running_elapsed)) => {
                if exited {
                    self.multiplexer_host_sync_buffer_summary(&buf_name);
                    return;
                }
                let effective_dur = duration.or(running_elapsed);
                let is_interactive_tui = !is_agent
                    && cmd
                        .as_deref()
                        .is_some_and(crate::terminal_name::is_interactive_tui_command);
                if !is_agent
                    && (is_interactive_tui
                        || (min_secs > 0
                            && !effective_dur.is_some_and(|d| {
                                d >= std::time::Duration::from_secs(min_secs as u64)
                            })))
                {
                    self.multiplexer_host_sync_buffer_summary(&buf_name);
                    return;
                }
                let custom_body = if !is_agent && let Some(cmd) = cmd {
                    let status = match exit_code {
                        Some(0) => "✓".to_string(),
                        Some(code) => format!("✗ exit {code}"),
                        None => "finished".to_string(),
                    };
                    let dur_part = effective_dur
                        .map(|d| format!(" ({}s)", d.as_secs()))
                        .unwrap_or_default();
                    Some(format!("{cmd} — {status}{dur_part}"))
                } else {
                    None
                };
                let allow_os_banner = !is_agent || (explicit_completion && !agent_uses_osc99);
                let wire_notif = if allow_os_banner && !wire_notified {
                    if let Some(t) = self.terminals.get_mut(&id) {
                        t.mark_wire_notified();
                    }
                    let kind = if is_agent {
                        crate::multiplexer::protocol::WireTermNotificationKind::AgentFinished
                    } else {
                        crate::multiplexer::protocol::WireTermNotificationKind::CommandFinished
                    };
                    Some(super::multiplexer_host::TermNotificationPayload {
                        title: buf_name.clone(),
                        body: custom_body
                            .clone()
                            .unwrap_or_else(|| format!("{buf_name} finished")),
                        exit_code: (!is_agent).then_some(exit_code).flatten(),
                        bell: is_agent && from_bell,
                        command_running: false,
                        kind,
                        notif_id: None,
                        duration_ms: effective_dur.map(|d| d.as_millis() as u64),
                        urgency: None,
                    })
                } else {
                    None
                };
                self.on_buffer_processing_finished_with_options(
                    &buf_name,
                    custom_body,
                    allow_os_banner,
                    wire_notif,
                    cx,
                );
            }
            None => {}
        }
    }

    /// Keep a single debounced timer armed for terminal `id` whenever its AI
    /// agent activity is backed by an idle-expiry deadline so the titlebar
    /// running dots automatically disappear once the agent goes quiet.
    pub(super) fn sync_terminal_activity_timer(&mut self, id: u64, cx: &mut Context<Self>) {
        self.sync_terminal_activity_timer_inner(id, false, cx);
    }

    fn sync_terminal_activity_timer_inner(
        &mut self,
        id: u64,
        from_bell: bool,
        cx: &mut Context<Self>,
    ) {
        self.reconcile_terminal_activity(id, from_bell, cx);
        let Some(delay) = self
            .terminals
            .get(&id)
            .and_then(|t| t.next_activity_timeout(std::time::Instant::now()))
        else {
            self.terminal_activity_timers.remove(&id);
            return;
        };
        if self.terminal_activity_timers.contains_key(&id) {
            return;
        }
        let timer = cx
            .background_executor()
            .timer(delay + std::time::Duration::from_millis(25));
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |ed, cx| {
                ed.terminal_activity_timers.remove(&id);
                ed.sync_terminal_activity_timer(id, cx);
                cx.notify();
            });
        });
        self.terminal_activity_timers.insert(id, task);
    }

    /// Schedule a lightweight one-shot timer for terminal `id` only while it has an actively
    /// running Kitty graphics animation, stepping frames and re-arming until stopped.
    pub(super) fn sync_terminal_animation_timer(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(delay_ms) = self
            .terminals
            .get(&id)
            .and_then(|t| t.next_animation_delay_ms())
        else {
            self.terminal_animation_timers.remove(&id);
            return;
        };
        if self.terminal_animation_timers.contains_key(&id) {
            return;
        }
        let step_ms = delay_ms.clamp(16, 1000);
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(step_ms));
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |ed, cx| {
                ed.terminal_animation_timers.remove(&id);
                let changed = ed
                    .terminals
                    .get(&id)
                    .is_some_and(|t| t.tick_animations(step_ms));
                ed.sync_terminal_animation_timer(id, cx);
                if changed {
                    cx.notify();
                }
            });
        });
        self.terminal_animation_timers.insert(id, task);
    }

    /// Apply a terminal event from its background event loop.
    pub(super) fn on_terminal_event(&mut self, id: u64, event: TermEvent, cx: &mut Context<Self>) {
        let mut check_rename = false;
        let mut from_bell = false;
        match event {
            TermEvent::Wakeup => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.refresh_foreground_args(false);
                    t.record_wakeup();
                    check_rename = true;
                }
            }
            TermEvent::Title(title) => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.record_title(title);
                    check_rename = true;
                }
            }
            TermEvent::Command(cmd) => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.record_shell_command(cmd);
                    check_rename = true;
                }
            }
            TermEvent::Prompt(mark) => {
                let mut start_hook_arg: Option<String> = None;
                let mut finish_hook_arg: Option<String> = None;
                let mut refresh_cwd: Option<PathBuf> = None;
                if let Some(t) = self.terminals.get_mut(&id) {
                    let finished = t.record_prompt_mark(mark);
                    check_rename = true;
                    match mark {
                        rustty::PromptMark::CommandExecuted => {
                            t.reset_wire_notification_latch();
                            let cmd = t.last_command.as_deref().unwrap_or("");
                            start_hook_arg = Some(format!("{}	{cmd}", t.buffer_name));
                        }
                        rustty::PromptMark::CommandFinished { exit_code } => {
                            let info = finished.unwrap_or(crate::terminal::FinishedCommandInfo {
                                command: t.last_command.clone(),
                                exit_code,
                                duration: t.last_command_duration,
                            });
                            let cmd = info.command.as_deref().unwrap_or("");
                            let code_str =
                                info.exit_code.map(|c| c.to_string()).unwrap_or_default();
                            let dur_ms = info
                                .duration
                                .map(|d| d.as_millis().to_string())
                                .unwrap_or_else(|| "0".to_string());
                            finish_hook_arg =
                                Some(format!("{}	{cmd}	{code_str}	{dur_ms}", t.buffer_name));
                            if t.remote_ssh_host.is_none() {
                                refresh_cwd = t.cwd.clone();
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(arg) = start_hook_arg {
                    self.run_hook_arg("terminal-command-start-hook", &arg);
                }
                if let Some(arg) = finish_hook_arg {
                    self.run_hook_arg("terminal-command-finish-hook", &arg);
                }
                if let Some(cwd) = refresh_cwd {
                    self.refresh_workspace_after_terminal_command(&cwd, cx);
                }
            }
            TermEvent::Progress(state) => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.record_progress(state);
                }
            }
            TermEvent::Bell => {
                from_bell = true;
                let mut idle_agent: Option<(String, String, bool, bool)> = None;
                if let Some(t) = self.terminals.get_mut(&id) {
                    let was_running = t.is_running_activity();
                    t.record_bell();
                    // An AI agent ringing BEL while already idle (e.g. awaiting
                    // approval) should surface an unread completion dot and
                    // (unless the agent manages its own OSC 99 banners) a single
                    // OS banner / multiplexer notification. When `was_running`
                    // was true, `reconcile_terminal_activity` below handles the
                    // single running -> idle transition so we never double-fire.
                    // Plain shell BELs (backspace, tab-complete, vim Esc) do
                    // not fire desktop or multiplexer notifications.
                    if !was_running && !t.exited && t.active_agent().is_some() {
                        let allow_alert = !t.agent_uses_osc99();
                        let send_wire = allow_alert && !t.wire_notified_since_input();
                        if send_wire {
                            t.mark_wire_notified();
                        }
                        let title = if t.title.is_empty() {
                            t.buffer_name.clone()
                        } else {
                            t.title.clone()
                        };
                        idle_agent = Some((t.buffer_name.clone(), title, allow_alert, send_wire));
                    }
                }
                if let Some((buf_name, title, allow_os_banner, send_wire)) = idle_agent {
                    let wire_notif =
                        send_wire.then(|| super::multiplexer_host::TermNotificationPayload {
                            title,
                            body: String::new(),
                            exit_code: None,
                            bell: true,
                            command_running: false,
                            kind: crate::multiplexer::protocol::WireTermNotificationKind::Bell,
                            notif_id: None,
                            duration_ms: None,
                            urgency: None,
                        });
                    self.on_buffer_processing_finished_with_options(
                        &buf_name,
                        None,
                        allow_os_banner,
                        wire_notif,
                        cx,
                    );
                }
            }
            TermEvent::WorkingDirectory(dir) => {
                let mut hook_dir = dir.clone();
                if let Some(t) = self.terminals.get_mut(&id) {
                    let remote_host = t
                        .working_directory_host()
                        .filter(|h| !crate::terminal::is_local_hostname(h));
                    if let Some(host) = remote_host {
                        hook_dir = format!("/ssh:{host}:{dir}");
                        t.remote_ssh_host = Some(host);
                        t.remote_ssh_cwd = Some(dir);
                        check_rename = true;
                    } else {
                        if t.remote_ssh_host.take().is_some() {
                            t.remote_ssh_cwd = None;
                            check_rename = true;
                        }
                        let p = PathBuf::from(&dir);
                        if p.is_dir() {
                            t.cwd = Some(p);
                            check_rename = true;
                        }
                    }
                }
                if self.active_terminal_id() == Some(id) {
                    self.publish_point();
                    self.run_hook_arg("terminal-cwd-hook", &hook_dir);
                }
            }
            TermEvent::ShellAction { verb, args } => {
                self.handle_terminal_shell_action(id, &verb, &args, cx);
            }
            TermEvent::ShellEnv(env) => {
                let label = env.label.clone().unwrap_or_default();
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.shell_env = env;
                }
                if self.active_terminal_id() == Some(id) {
                    self.publish_point();
                    self.run_hook_arg("terminal-env-hook", &label);
                }
            }
            TermEvent::ClipboardWrite { selection, text } => {
                if text.len() <= MAX_OSC52_BYTES {
                    self.multiplexer_host_on_terminal_clipboard(id, &selection, &text);
                }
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
            TermEvent::Notification(notif) => {
                let app_active = self.is_app_active(cx);
                let is_active_term =
                    self.blink.window_active && self.active_terminal_id() == Some(id);
                let is_low = notif.urgency == rustty::NotificationUrgency::Low;
                let is_critical = notif.urgency == rustty::NotificationUrgency::Critical;
                let Some((buf_name, fallback, is_running, wire_notified)) =
                    self.terminals.get_mut(&id).map(|t| {
                        let fallback = if t.title.is_empty() {
                            crate::notify::APP_NAME.to_string()
                        } else {
                            t.title.clone()
                        };
                        t.mark_agent_uses_osc99();
                        (
                            t.buffer_name.clone(),
                            fallback,
                            t.is_running_activity(),
                            t.wire_notified_since_input(),
                        )
                    })
                else {
                    return;
                };
                if !is_active_term && let Some(doc) = self.doc_mut(&buf_name) {
                    doc.has_unread_completion = true;
                }
                if is_low {
                    self.multiplexer_host_sync_buffer_summary(&buf_name);
                } else {
                    let already_notified = self
                        .doc_by_name(&buf_name)
                        .is_some_and(|doc| doc.banner_sent_since_focus);
                    let should_show_os = !app_active
                        && cx.global::<crate::settings::Settings>().notify_on_finish()
                        && (!already_notified || is_critical);
                    let should_send_wire = !wire_notified || is_critical;
                    if should_show_os && let Some(t) = self.terminals.get_mut(&id) {
                        t.record_osc99_notification(&notif);
                    }
                    if should_send_wire {
                        if let Some(t) = self.terminals.get_mut(&id) {
                            t.mark_wire_notified();
                        }
                        let wire_title = if notif.title.is_empty() {
                            fallback.clone()
                        } else {
                            notif.title.clone()
                        };
                        self.multiplexer_host_on_term_notification(
                            &buf_name,
                            super::multiplexer_host::TermNotificationPayload {
                                title: wire_title,
                                body: notif.body.clone(),
                                exit_code: None,
                                bell: false,
                                command_running: is_running,
                                kind:
                                    crate::multiplexer::protocol::WireTermNotificationKind::Desktop,
                                notif_id: (!notif.id.is_empty()).then_some(notif.id.clone()),
                                duration_ms: None,
                                urgency: Some(notif.urgency as u8),
                            },
                        );
                    } else {
                        self.multiplexer_host_sync_buffer_summary(&buf_name);
                    }
                    if should_show_os {
                        if let Some(doc) = self.doc_mut(&buf_name) {
                            doc.banner_sent_since_focus = true;
                        }
                        // Replace any earlier generic completion banner for this
                        // terminal so the richer OSC 99 banner never stacks with it.
                        crate::notify::dismiss_completion_banner(cx, &buf_name);
                        crate::notify::send_terminal_notification(cx, id, &notif, &fallback);
                    }
                }
            }
            TermEvent::NotificationClose(notif_id) => {
                if let Some(t) = self.terminals.get_mut(&id) {
                    t.close_osc99_notification(&notif_id);
                }
                crate::notify::dismiss_terminal_notification(cx, id, &notif_id);
            }
            TermEvent::Exit => {
                // Guard against duplicate exit notifications so
                // `terminal-exit-hook` only runs once per terminal.
                self.terminal_activity_timers.remove(&id);
                self.terminal_animation_timers.remove(&id);
                if let Some(t) = self.terminals.get_mut(&id)
                    && !t.exited
                {
                    t.exited = true;
                    t.clear_agent_activity();
                    let name = t.buffer_name.clone();
                    self.echo(format!("Terminal {name} exited"), cx);
                    // Let Scheme react (close the pane, restart, …) — called
                    // with the terminal's buffer name.
                    self.run_hook_arg("terminal-exit-hook", &name);
                }
            }
        }
        if check_rename {
            self.maybe_auto_rename_terminal(id);
        }
        self.sync_terminal_activity_timer_inner(id, from_bell, cx);
        self.sync_terminal_animation_timer(id, cx);
        self.multiplexer_host_on_terminal_wakeup(id, cx);
        cx.notify();
    }

    /// Handle a user click/activation on a Kitty `OSC 99` notification belonging to `term_id`.
    /// Returns `Some(should_focus)` if this editor owns `term_id`.
    pub fn on_terminal_notification_response(
        &mut self,
        term_id: u64,
        notif_id: &str,
        button_index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let (buf_name, should_focus) = {
            let t = self.terminals.get_mut(&term_id)?;
            let focus = t.on_osc99_activated(notif_id, button_index);
            (t.buffer_name.clone(), focus)
        };
        if should_focus {
            self.focus_notification_buffer(&buf_name, cx);
        }
        Some(should_focus)
    }

    // --- OSC 133 semantic prompt navigation & output copy -----------------

    pub(super) fn terminal_prev_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        if let Some(t) = self.terminals.get(&tid) {
            if t.jump_prev_prompt() {
                cx.notify();
            } else {
                self.echo("No earlier prompt", cx);
            }
        } else {
            self.multiplexer_client_prompt_nav_term(tid, -1);
        }
    }

    pub(super) fn terminal_next_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        if let Some(t) = self.terminals.get(&tid) {
            if t.jump_next_prompt() {
                cx.notify();
            } else {
                self.echo("No later prompt", cx);
            }
        } else {
            self.multiplexer_client_prompt_nav_term(tid, 1);
        }
    }

    pub(super) fn terminal_copy_last_output(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        if let Some(t) = self.terminals.get(&tid) {
            match t.last_command_output() {
                Some(text) if !text.is_empty() => {
                    let lines = text.lines().count();
                    self.set_clipboard(&text, cx);
                    self.echo(format!("Copied last command output ({lines} lines)"), cx);
                }
                Some(_) => self.echo("Last command produced no output", cx),
                None => self.echo("No semantic prompt marks in terminal", cx),
            }
        } else {
            self.multiplexer_client_prompt_nav_term(tid, 0);
        }
    }

    /// Pop the most recent `OSC 133` command's output into `*Term Output*`
    /// (`compile-mode`) so `Enter` and `M-g n`/`M-g p` jump to errors.
    pub(super) fn terminal_open_last_output(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let Some(t) = self.terminals.get(&tid) else {
            self.echo(
                "Last command output buffer is only available for local terminals",
                cx,
            );
            return;
        };
        match t.last_command_output() {
            Some(text) => {
                let dir = t
                    .cwd
                    .as_deref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.process_cwd.clone());
                let cmd = t.last_command.clone().unwrap_or_default();
                let exit_str = t
                    .last_exit_code()
                    .map(|c| c.to_string())
                    .unwrap_or_default();
                let expr = format!(
                    "(term-display-last-output {} {} {} {})",
                    scheme_quote_str(&dir),
                    scheme_quote_str(&cmd),
                    scheme_quote_str(&exit_str),
                    scheme_quote_str(&text),
                );
                self.run_script(&expr, cx);
            }
            None => self.echo("No semantic prompt marks in terminal", cx),
        }
    }

    /// Propagate active terminal project/toolchain env vars (`VIRTUAL_ENV`,
    /// `CONDA_PREFIX`, `CONDA_DEFAULT_ENV`, `IN_NIX_SHELL`, `DIRENV_DIR`) into
    /// spawned subprocesses (`compile`, `make-process`, etc.).
    pub(super) fn apply_active_terminal_shell_env(&self, cmd: &mut std::process::Command) {
        let vars = self
            .active_terminal_id()
            .and_then(|tid| self.terminals.get(&tid))
            .map(|t| &t.shell_env.vars)
            .filter(|v| !v.is_empty())
            .or_else(|| {
                let active_dir = self.active.path.as_deref().and_then(Path::parent);
                let dir = active_dir?;
                self.terminals
                    .values()
                    .find(|t| {
                        !t.exited
                            && !t.shell_env.vars.is_empty()
                            && t.cwd
                                .as_deref()
                                .is_some_and(|cwd| dir.starts_with(cwd) || cwd.starts_with(dir))
                    })
                    .map(|t| &t.shell_env.vars)
            });
        let Some(vars) = vars else {
            return;
        };
        for (k, v) in vars {
            cmd.env(k, v);
        }
        // Prepend active virtualenv/conda bin directory to PATH if not already present.
        let bin_dir = vars
            .get("VIRTUAL_ENV")
            .or_else(|| vars.get("CONDA_PREFIX"))
            .map(|root| {
                #[cfg(windows)]
                {
                    PathBuf::from(root).join("Scripts")
                }
                #[cfg(not(windows))]
                {
                    PathBuf::from(root).join("bin")
                }
            });
        if let Some(bin) = bin_dir
            && bin.is_dir()
        {
            let cur_path = std::env::var_os("PATH").unwrap_or_default();
            let already = std::env::split_paths(&cur_path).any(|p| p == bin);
            if !already {
                let mut paths = vec![bin];
                paths.extend(std::env::split_paths(&cur_path));
                if let Ok(joined) = std::env::join_paths(paths) {
                    cmd.env("PATH", joined);
                }
            }
        }
    }

    /// Lightweight post-command workspace refresh (`OSC 133;D`): auto-revert
    /// unmodified local buffers under `cwd` (when `auto-revert` is enabled) and
    /// notify watched directories (Magit, Dired, Dired Sidebar) overlapping `cwd`.
    fn refresh_workspace_after_terminal_command(&mut self, cwd: &Path, cx: &mut Context<Self>) {
        if cx.global::<crate::settings::Settings>().auto_revert() {
            let paths: Vec<PathBuf> = self
                .docs()
                .filter_map(|d| d.path.clone())
                .filter(|p| !crate::remote::is_remote(p) && p.starts_with(cwd))
                .collect();
            for path in paths {
                self.auto_revert_file(&path, cx);
            }
        }
        let mut to_notify: Vec<PathBuf> = Vec::new();
        for dir in &self.fs.dirs {
            if (dir.starts_with(cwd) || cwd.starts_with(dir)) && !to_notify.iter().any(|d| d == dir)
            {
                to_notify.push(dir.clone());
            }
        }
        for root in &self.fs.trees {
            if (root.starts_with(cwd) || cwd.starts_with(root))
                && !to_notify.iter().any(|d| d == root)
            {
                to_notify.push(root.clone());
            }
        }
        for dir in to_notify {
            self.dispatch_dir_changed(&dir);
        }
    }

    /// Resolve a path argument from an `OSC 51;E` shell helper against terminal `id`'s
    /// local `cwd` or remote SSH host/cwd, splitting optional `:line[:col]` when `parse_line_col`.
    fn resolve_shell_action_path(
        &self,
        term_id: u64,
        raw: &str,
        parse_line_col: bool,
    ) -> (PathBuf, Option<usize>, Option<usize>) {
        let (path_part, line, col) = if parse_line_col {
            crate::terminal::split_path_line_col(raw)
        } else {
            (raw, None, None)
        };
        if let Some(t) = self.terminals.get(&term_id)
            && let Some(host) = t.remote_ssh_host.as_deref()
        {
            let remote_cwd = t.remote_ssh_cwd.as_deref().unwrap_or("/");
            let resolved = crate::terminal::resolve_remote_posix_path(remote_cwd, path_part);
            return (PathBuf::from(format!("/ssh:{host}:{resolved}")), line, col);
        }
        let path = if let Some(rest) = path_part.strip_prefix("~/") {
            crate::runtime::home_dir()
                .map(|h| h.join(rest))
                .unwrap_or_else(|| PathBuf::from(path_part))
        } else {
            let p = Path::new(path_part);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                let base = self
                    .terminals
                    .get(&term_id)
                    .and_then(|t| t.cwd.clone())
                    .unwrap_or_else(|| PathBuf::from(&self.process_cwd));
                base.join(p)
            }
        };
        (path, line, col)
    }

    /// Handle an allowlisted `OSC 51;E;<verb>;<args...>` host action emitted by
    /// shell helper functions (`m`, `mdiff`, `mgit`, `mdired`, `mhex`).
    fn handle_terminal_shell_action(
        &mut self,
        term_id: u64,
        verb: &str,
        args: &[String],
        cx: &mut Context<Self>,
    ) {
        match verb {
            "find-file" => {
                if args.is_empty() {
                    self.echo("m: pass one or more file paths", cx);
                    return;
                }
                for arg in args {
                    if arg.trim().is_empty() {
                        continue;
                    }
                    let (path, line, col) = self.resolve_shell_action_path(term_id, arg, true);
                    self.open_file_at(path, line, col, cx);
                }
            }
            "ediff" => {
                if args.len() < 2 {
                    self.echo("mdiff: pass two file paths", cx);
                    return;
                }
                let (a, _, _) = self.resolve_shell_action_path(term_id, &args[0], false);
                let (b, _, _) = self.resolve_shell_action_path(term_id, &args[1], false);
                let expr = format!(
                    "(ediff-render {} {})",
                    scheme_quote_str(&a.to_string_lossy()),
                    scheme_quote_str(&b.to_string_lossy()),
                );
                self.run_script(&expr, cx);
            }
            "magit" => {
                let raw = args.first().map(String::as_str).unwrap_or(".");
                let (dir, _, _) = self.resolve_shell_action_path(term_id, raw, false);
                let expr = format!(
                    "(magit-status-in {})",
                    scheme_quote_str(&dir.to_string_lossy())
                );
                self.run_script(&expr, cx);
            }
            "dired" => {
                let raw = args.first().map(String::as_str).unwrap_or(".");
                let (dir, _, _) = self.resolve_shell_action_path(term_id, raw, false);
                let expr = format!("(dired-in {})", scheme_quote_str(&dir.to_string_lossy()));
                self.run_script(&expr, cx);
            }
            "hex" => {
                let Some(arg) = args.first().filter(|a| !a.trim().is_empty()) else {
                    self.echo("mhex: pass a file path", cx);
                    return;
                };
                let (path, _, _) = self.resolve_shell_action_path(term_id, arg, false);
                let path_str = path.to_string_lossy().into_owned();
                self.hex_find_file(&path_str, cx);
            }
            _ => {}
        }
    }

    // --- Scrollback search ------------------------------------------------

    pub(super) fn terminal_search_start(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.active_terminal_id() else {
            self.echo("No active terminal", cx);
            return;
        };
        let saved_display_offset = if let Some(t) = self.terminals.get(&tid) {
            t.display_offset()
        } else if let Some(rt) = self.multiplexer_clients.remote_terminals.get(&tid) {
            rt.display_offset
        } else {
            return;
        };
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
        let saved_off = st.saved_display_offset;
        st.query = query.clone();
        // Smart-case: uppercase letters in the query switch to case-sensitive matching.
        let case_sensitive = query.chars().any(char::is_uppercase);
        st.case_sensitive = case_sensitive;
        if let Some(t) = self.terminals.get(&tid) {
            if query.is_empty() {
                st.matches.clear();
                st.current = None;
                t.set_display_offset(saved_off);
                if let Some(mb) = self.minibuffer.as_mut() {
                    mb.message = String::new();
                }
                cx.notify();
                return;
            }
            let matches = t.search_matches(&query, case_sensitive);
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
        } else if self.multiplexer_clients.remote_terminals.contains_key(&tid) {
            if query.is_empty() {
                st.matches.clear();
                st.current = None;
                if let Some(mb) = self.minibuffer.as_mut() {
                    mb.message = String::new();
                }
                self.multiplexer_client_set_term_offset(tid, saved_off, cx);
                return;
            }
            self.multiplexer_client_search_term(tid, query, case_sensitive);
            cx.notify();
        }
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
        let total = st.matches.len();
        if let Some(mb) = self.minibuffer.as_mut() {
            mb.message = format!("[{}/{}]", next + 1, total);
        }
        if let Some(t) = self.terminals.get(&tid) {
            t.scroll_to_absolute_line(target_line);
        } else if let Some(sb) = self
            .multiplexer_clients
            .remote_terminals
            .get(&tid)
            .map(|rt| rt.snapshot.scrollback_count)
        {
            let target_off = sb.saturating_sub(target_line);
            self.multiplexer_client_set_term_offset(tid, target_off, cx);
        }
        cx.notify();
    }

    pub(super) fn terminal_search_accept(&mut self, cx: &mut Context<Self>) {
        // Keep scrolled position and highlight until next key input or new search.
        cx.notify();
    }

    pub(super) fn terminal_search_abort(&mut self, cx: &mut Context<Self>) {
        if let Some(st) = self.terminal_search.take() {
            if let Some(t) = self.terminals.get(&st.term_id) {
                t.set_display_offset(st.saved_display_offset);
            } else if self
                .multiplexer_clients
                .remote_terminals
                .contains_key(&st.term_id)
            {
                self.multiplexer_client_set_term_offset(st.term_id, st.saved_display_offset, cx);
            }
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
            self.multiplexer_clients.last_hover_link_query = None;
            if self.terminal_hover.take().is_some() {
                cx.notify();
            }
            return false;
        };
        let Some(tid) = self.pane_terminal_id(pane) else {
            self.multiplexer_clients.last_hover_link_query = None;
            if self.terminal_hover.take().is_some() {
                cx.notify();
            }
            return false;
        };
        if !link_mod {
            self.multiplexer_clients.last_hover_link_query = None;
            if self.terminal_hover.take().is_some() {
                cx.notify();
            }
            return true;
        }
        if let Some((row, col, _)) = self.terminal_cell_at(tid, pos) {
            if let Some(t) = self.terminals.get(&tid) {
                let fallback = PathBuf::from(&self.process_cwd);
                let next =
                    t.link_at_viewport(row, col, &fallback)
                        .map(|(target, start_col, end_col)| TerminalHoverLink {
                            term_id: tid,
                            row,
                            start_col,
                            end_col,
                            target,
                        });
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
            } else if self.multiplexer_clients.remote_terminals.contains_key(&tid) {
                self.multiplexer_client_resolve_term_link(tid, row, col, false);
            }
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
        if let Some(t) = self.terminals.get(&tid) {
            let fallback = PathBuf::from(&self.process_cwd);
            let Some((target, _, _)) = t.link_at_viewport(row, col, &fallback) else {
                return false;
            };
            match target {
                TermLinkTarget::Url(url) => self.open_terminal_url(&url, cx),
                TermLinkTarget::File { path, line, col } => {
                    self.open_file_at(path, line, col, cx);
                }
            }
            return true;
        }
        if let Some(host_alias) = self
            .multiplexer_clients
            .remote_terminals
            .get(&tid)
            .map(|rt| rt.host_alias.clone())
        {
            if let Some(h) = self.terminal_hover.as_ref()
                && h.term_id == tid
                && h.row == row
                && col >= h.start_col
                && col <= h.end_col
            {
                let target = h.target.clone();
                self.open_remote_term_link_target(&host_alias, target, cx);
                return true;
            }
            return self.multiplexer_client_resolve_term_link(tid, row, col, true);
        }
        false
    }

    /// Open a terminal URL in the user's default browser and echo the result.
    pub(super) fn open_terminal_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(e) = crate::update::open_url(url) {
            self.echo(format!("Failed to open URL: {e}"), cx);
        } else {
            self.echo(format!("Opened {url}"), cx);
        }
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

/// Collapse redundant [`TermEvent::Wakeup`] entries within a drained batch
/// while preserving exact ordering of all other terminal events (`Title`,
/// `Command`, `Prompt`, `Bell`, `Exit`, etc.).
pub(super) fn coalesce_term_events(events: Vec<(u64, TermEvent)>) -> Vec<(u64, TermEvent)> {
    let mut out: Vec<(u64, TermEvent)> = Vec::with_capacity(events.len());
    let mut pending_wakeups: Vec<u64> = Vec::new();
    for (id, ev) in events {
        if matches!(ev, TermEvent::Wakeup) {
            if !pending_wakeups.contains(&id) {
                pending_wakeups.push(id);
            }
        } else {
            if let Some(pos) = pending_wakeups.iter().position(|&wid| wid == id) {
                pending_wakeups.remove(pos);
                out.push((id, TermEvent::Wakeup));
            }
            out.push((id, ev));
        }
    }
    for id in pending_wakeups {
        out.push((id, TermEvent::Wakeup));
    }
    out
}

/// Format one or more dropped filesystem paths for pasting into a terminal.
pub(in crate::editor) fn format_terminal_drop_paths(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| shell_escape_terminal_path(p))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quote `s` as a Scheme string literal (escaping `\`, `"`, `\n`, `\r`, `\t`).
fn scheme_quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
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

    #[test]
    fn coalesce_term_events_collapses_wakeups_while_preserving_event_order() {
        let batch = vec![
            (1, TermEvent::Wakeup),
            (1, TermEvent::Wakeup),
            (2, TermEvent::Wakeup),
            (1, TermEvent::Title("agy".into())),
            (1, TermEvent::Wakeup),
            (1, TermEvent::Wakeup),
            (2, TermEvent::Wakeup),
            (1, TermEvent::Exit),
        ];
        let collapsed = coalesce_term_events(batch);
        assert_eq!(collapsed.len(), 5);
        assert!(matches!(collapsed[0], (1, TermEvent::Wakeup)));
        assert!(matches!(&collapsed[1], (1, TermEvent::Title(t)) if t == "agy"));
        assert!(matches!(collapsed[2], (1, TermEvent::Wakeup)));
        assert!(matches!(collapsed[3], (1, TermEvent::Exit)));
        assert!(matches!(collapsed[4], (2, TermEvent::Wakeup)));
    }
}
