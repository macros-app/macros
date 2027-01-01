//! Shared terminal wire-protocol adapters between `rustty` and `multiplexer-protocol`.
//!
//! Used by both the GUI multiplexer host (`src/editor/multiplexer_host.rs`),
//! the headless daemon (`src/multiplexer/daemon.rs`), and the remote terminal
//! client (`src/editor/multiplexer_client.rs`) so color palette fidelity,
//! keyboard/mouse modes, OSC 133 prompt marks, Kitty Graphics images, and link
//! targets stay in lockstep with zero duplication.

use std::collections::HashMap;
use std::path::PathBuf;

use rustty::{
    CellFlags, CursorShape, KeyModifiers, KittyKeyboardFlags, MouseButton, MouseEncoding,
    MouseEventKind, MouseTrackingMode, PromptMark, StyleFlags, TerminalColor, TerminalModes,
    TerminalRgb, TerminalSnapshot, UnderlineStyle,
};
use sha2::Digest as _;

use crate::terminal::{TermLinkTarget, encode_kitty_image_png};

use super::protocol::{
    ClientId, HOST_CLIENT_ID, TerminalResizePolicy, WireTermDelta, WireTermImagePlacement,
    WireTermLinkTarget, WireTermModes, WireTermPromptMark, WireTermRow, WireTermRun,
    WireTermSnapshot,
};

pub fn wire_modes_from_rustty(modes: TerminalModes, kitty: KittyKeyboardFlags) -> WireTermModes {
    let mouse_tracking = match modes.mouse_tracking {
        MouseTrackingMode::None => 0,
        MouseTrackingMode::X10 => 1,
        MouseTrackingMode::Normal => 2,
        MouseTrackingMode::ButtonEvent => 3,
        MouseTrackingMode::AnyEvent => 4,
    };
    let mouse_encoding = match modes.mouse_encoding {
        MouseEncoding::X10 => 0,
        MouseEncoding::Sgr => 1,
    };
    WireTermModes {
        application_cursor_keys: modes.application_cursor_keys,
        application_keypad: modes.application_keypad,
        bracketed_paste: modes.bracketed_paste,
        focus_events: modes.focus_events,
        alternate_screen: modes.alternate_screen,
        mouse_tracking,
        mouse_encoding,
        kitty_keyboard_flags: kitty.bits(),
    }
}

pub fn rustty_modes_from_wire(w: WireTermModes) -> (TerminalModes, KittyKeyboardFlags) {
    let modes = TerminalModes {
        application_cursor_keys: w.application_cursor_keys,
        application_keypad: w.application_keypad,
        bracketed_paste: w.bracketed_paste,
        focus_events: w.focus_events,
        alternate_screen: w.alternate_screen,
        mouse_tracking: match w.mouse_tracking {
            1 => MouseTrackingMode::X10,
            2 => MouseTrackingMode::Normal,
            3 => MouseTrackingMode::ButtonEvent,
            4 => MouseTrackingMode::AnyEvent,
            _ => MouseTrackingMode::None,
        },
        mouse_encoding: match w.mouse_encoding {
            1 => MouseEncoding::Sgr,
            _ => MouseEncoding::X10,
        },
        ..Default::default()
    };
    (modes, KittyKeyboardFlags::from_bits(w.kitty_keyboard_flags))
}

pub fn wire_mouse_to_rustty(
    button: u8,
    kind: u8,
    modifiers: u8,
) -> Option<(MouseButton, MouseEventKind, KeyModifiers)> {
    let btn = match button {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        3 => MouseButton::WheelUp,
        4 => MouseButton::WheelDown,
        5 => MouseButton::Release,
        6 => MouseButton::WheelLeft,
        7 => MouseButton::WheelRight,
        8 => MouseButton::Back,
        9 => MouseButton::Forward,
        _ => return None,
    };
    let ev = match kind {
        0 => MouseEventKind::Press,
        1 => MouseEventKind::Release,
        2 => MouseEventKind::Move,
        _ => return None,
    };
    Some((btn, ev, KeyModifiers::from_bits(modifiers)))
}

pub fn rustty_mouse_to_wire(
    button: MouseButton,
    kind: MouseEventKind,
    modifiers: KeyModifiers,
) -> (u8, u8, u8) {
    let btn = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 3,
        MouseButton::WheelDown => 4,
        MouseButton::Release => 5,
        MouseButton::WheelLeft => 6,
        MouseButton::WheelRight => 7,
        MouseButton::Back => 8,
        MouseButton::Forward => 9,
    };
    let ev = match kind {
        MouseEventKind::Press => 0,
        MouseEventKind::Release => 1,
        MouseEventKind::Move => 2,
    };
    (btn, ev, modifiers.bits())
}

pub fn cursor_shape_to_u8(shape: CursorShape) -> u8 {
    match shape {
        CursorShape::Block => 0,
        CursorShape::Underline => 1,
        CursorShape::Bar => 2,
    }
}

pub fn u8_to_cursor_shape(v: u8) -> CursorShape {
    match v {
        1 => CursorShape::Underline,
        2 => CursorShape::Bar,
        _ => CursorShape::Block,
    }
}

pub fn wire_link_from_term_target(target: TermLinkTarget) -> WireTermLinkTarget {
    match target {
        TermLinkTarget::Url(url) => WireTermLinkTarget::Url { url },
        TermLinkTarget::File { path, line, col } => WireTermLinkTarget::File {
            path: path.to_string_lossy().into_owned(),
            line,
            col,
        },
    }
}

pub fn term_target_from_wire_link(target: WireTermLinkTarget) -> TermLinkTarget {
    match target {
        WireTermLinkTarget::Url { url } => TermLinkTarget::Url(url),
        WireTermLinkTarget::File { path, line, col } => TermLinkTarget::File {
            path: PathBuf::from(path),
            line,
            col,
        },
    }
}

/// Split a `TerminalColor` into `(explicit_rgb, ansi_index_0_15)` so clients
/// can theme ANSI 0..=15 colors and default fg/bg locally while preserving
/// 256-color (16..=255) and 24-bit RGB colors accurately.
fn encode_term_color(snap: &TerminalSnapshot, color: TerminalColor) -> (Option<u32>, Option<u8>) {
    match color {
        TerminalColor::Default => (None, None),
        TerminalColor::Palette(idx @ 0..=15) => (None, Some(idx)),
        TerminalColor::Palette(idx) => {
            let rgb = snap.palette.resolve(TerminalColor::Palette(idx), true);
            (Some(rgb.to_hex()), None)
        }
        TerminalColor::Rgb(r, g, b) => (Some(TerminalRgb::new(r, g, b).to_hex()), None),
    }
}

/// Serialize the rows and OSC 133 prompt marks of a [`TerminalSnapshot`] into
/// RLE-friendly [`WireTermRow`]s and sparse `(row, WireTermPromptMark)` entries.
pub fn snapshot_rows_and_marks(
    snap: &TerminalSnapshot,
) -> (Vec<WireTermRow>, Vec<(usize, WireTermPromptMark)>) {
    let rows = snap.rows;
    let cols = snap.cols;
    let mut lines = Vec::with_capacity(rows);
    let mut prompt_marks = Vec::new();

    for (r, row) in snap.lines.iter().enumerate().take(rows) {
        if let Some(PromptMark::PromptStart) = row.prompt_mark {
            let mark = match row.command_exit_code {
                Some(0) => WireTermPromptMark::Success,
                Some(code) => WireTermPromptMark::Failure { code },
                None => WireTermPromptMark::Prompt,
            };
            prompt_marks.push((r, mark));
        }

        let mut runs: Vec<WireTermRun> = Vec::new();
        let mut pending_spaces = 0usize;
        for &cell in row.cells.iter().take(cols) {
            if cell.is_wide_spacer() {
                continue;
            }
            let style = snap.styles.get(cell.style_id);
            let cluster = if cell.is_empty() || style.flags.contains(StyleFlags::INVISIBLE) {
                " "
            } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
                let s = snap.graphemes.get(cell.codepoint);
                if s.is_empty() { " " } else { s }
            } else {
                ""
            };
            let single_ch = if cluster.is_empty() {
                char::from_u32(cell.codepoint).unwrap_or(' ')
            } else {
                ' '
            };

            let (fg, fg_ansi) = encode_term_color(snap, style.foreground);
            let (bg, bg_ansi) = encode_term_color(snap, style.background);
            let underline_style = style.underline_style as u8;
            let underline_color = if style.underline_style != UnderlineStyle::None
                && style.underline_color != TerminalColor::Default
            {
                let rgb = snap.palette.resolve(style.underline_color, true);
                Some(rgb.to_hex())
            } else {
                None
            };
            let has_hyperlink = cell.hyperlink_id != 0;
            let flags = u8::from(style.flags.contains(StyleFlags::BOLD))
                | (u8::from(style.flags.contains(StyleFlags::ITALIC)) << 1)
                | (u8::from(underline_style != 0) << 2)
                | (u8::from(style.flags.contains(StyleFlags::FAINT)) << 3)
                | (u8::from(style.flags.contains(StyleFlags::INVERSE)) << 4)
                | (u8::from(style.flags.contains(StyleFlags::STRIKETHROUGH)) << 5);

            let is_plain_blank = (cluster == " " || (cluster.is_empty() && single_ch == ' '))
                && bg.is_none()
                && bg_ansi.is_none()
                && underline_style == 0
                && flags == 0
                && !has_hyperlink;
            if is_plain_blank {
                pending_spaces += if cell.is_wide() { 2 } else { 1 };
                continue;
            }
            if pending_spaces > 0 {
                let pad = " ".repeat(pending_spaces);
                push_term_run(&mut runs, &pad, None, None, None, None, 0, 0, None, false);
                pending_spaces = 0;
            }
            let mut single_buf = [0u8; 4];
            let cell_str = if cluster.is_empty() {
                single_ch.encode_utf8(&mut single_buf)
            } else {
                cluster
            };
            push_term_run(
                &mut runs,
                cell_str,
                fg,
                bg,
                fg_ansi,
                bg_ansi,
                flags,
                underline_style,
                underline_color,
                has_hyperlink,
            );
        }
        lines.push(WireTermRow { row: r, runs });
    }

    (lines, prompt_marks)
}

#[allow(clippy::too_many_arguments)]
fn push_term_run(
    runs: &mut Vec<WireTermRun>,
    text: &str,
    fg: Option<u32>,
    bg: Option<u32>,
    fg_ansi: Option<u8>,
    bg_ansi: Option<u8>,
    flags: u8,
    underline_style: u8,
    underline_color: Option<u32>,
    has_hyperlink: bool,
) {
    if let Some(last) = runs.last_mut()
        && last.fg == fg
        && last.bg == bg
        && last.fg_ansi == fg_ansi
        && last.bg_ansi == bg_ansi
        && last.flags == flags
        && last.underline_style == underline_style
        && last.underline_color == underline_color
        && last.has_hyperlink == has_hyperlink
    {
        last.text.push_str(text);
        return;
    }
    runs.push(WireTermRun {
        text: text.to_string(),
        fg,
        bg,
        fg_ansi,
        bg_ansi,
        flags,
        underline_style,
        underline_color,
        has_hyperlink,
    });
}

/// Extract visible Kitty Graphics placements from `snap`, encoding any referenced
/// images as PNG bytes and registering them via `register_blob(sha256, png_bytes)`.
pub fn snapshot_kitty_images(
    snap: &TerminalSnapshot,
    register_blob: &mut dyn FnMut(String, Vec<u8>),
) -> Vec<WireTermImagePlacement> {
    if snap.graphics.placements.is_empty() {
        return Vec::new();
    }
    let viewport_top = snap.scrollback_count.saturating_sub(snap.display_offset) as i32;
    let mut out = Vec::new();
    for pl in &snap.graphics.placements {
        if pl.is_virtual || pl.is_alternate_screen != snap.is_alternate_screen {
            continue;
        }
        let Some(img) = snap.graphics.images.get(&pl.image_id) else {
            continue;
        };
        let Some((png, pixel_width, pixel_height)) = encode_kitty_image_png(img) else {
            continue;
        };
        let sha256: String = sha2::Sha256::digest(&png)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        register_blob(sha256.clone(), png);
        let vrow = if snap.is_alternate_screen {
            pl.row as i32
        } else {
            let evicted_delta = snap.scrollback_evicted.saturating_sub(pl.evicted_base) as i32;
            pl.row as i32 - evicted_delta - viewport_top
        };
        out.push(WireTermImagePlacement {
            sha256,
            row: vrow,
            col: pl.col,
            columns: pl.columns,
            rows: pl.rows,
            pixel_width,
            pixel_height,
            z_index: pl.z_index,
        });
    }
    out
}

/// Build a full [`WireTermSnapshot`] from a live `rustty::TerminalSnapshot`.
pub fn build_wire_term_snapshot(
    snap: &TerminalSnapshot,
    title: String,
    exited: bool,
    cwd: Option<String>,
    register_blob: &mut dyn FnMut(String, Vec<u8>),
) -> WireTermSnapshot {
    let (lines, prompt_marks) = snapshot_rows_and_marks(snap);
    let images = snapshot_kitty_images(snap, register_blob);
    let cursor_visible = snap.cursor.visible && snap.display_offset == 0;
    WireTermSnapshot {
        cols: snap.cols as u16,
        rows: snap.rows as u16,
        cursor_col: snap.cursor.col as u16,
        cursor_row: snap.cursor.row as u16,
        cursor_visible,
        cursor_shape: cursor_shape_to_u8(snap.cursor.shape),
        title,
        exited,
        lines,
        modes: wire_modes_from_rustty(snap.modes, snap.kitty_keyboard_flags),
        cwd: cwd.or_else(|| snap.working_directory.clone()),
        scrollback_count: snap.scrollback_count,
        prompt_marks,
        images,
    }
}

/// Compute changed rows between `prev` and `next` snapshots.
pub fn diff_term_rows(prev: Option<&[WireTermRow]>, next: &[WireTermRow]) -> Vec<WireTermRow> {
    let Some(prev) = prev else {
        return next.to_vec();
    };
    next.iter()
        .enumerate()
        .filter(|(i, row)| prev.get(*i) != Some(*row))
        .map(|(_, row)| row.clone())
        .collect()
}

/// Incremental terminal frame differ shared by the GUI multiplexer host and
/// headless daemon. Tracks the last broadcast rows, prompt marks, and Kitty
/// image placements and converts a fresh [`WireTermSnapshot`] into a compact
/// [`WireTermDelta`].
#[derive(Debug, Default, Clone)]
pub struct TermDeltaTracker {
    last_rows: Option<Vec<WireTermRow>>,
    last_prompt_marks: Vec<(usize, WireTermPromptMark)>,
    last_images: Vec<WireTermImagePlacement>,
}

impl TermDeltaTracker {
    /// Seed the tracker from an initial full snapshot (e.g. on subscribe) so
    /// the next delta only sends rows/marks/images that actually changed.
    pub fn seed(&mut self, snap: &WireTermSnapshot) {
        self.last_rows = Some(snap.lines.clone());
        self.last_prompt_marks = snap.prompt_marks.clone();
        self.last_images = snap.images.clone();
    }

    /// Diff `snap` against the previously recorded state, update the tracker,
    /// and return the resulting [`WireTermDelta`].
    pub fn diff_snapshot(&mut self, snap: WireTermSnapshot) -> WireTermDelta {
        let dirty_rows = diff_term_rows(self.last_rows.as_deref(), &snap.lines);
        let prompt_marks =
            (snap.prompt_marks != self.last_prompt_marks).then(|| snap.prompt_marks.clone());
        let images = (snap.images != self.last_images).then(|| snap.images.clone());
        self.last_rows = Some(snap.lines);
        self.last_prompt_marks = snap.prompt_marks;
        self.last_images = snap.images;
        WireTermDelta {
            cols: snap.cols,
            rows: snap.rows,
            cursor_col: snap.cursor_col,
            cursor_row: snap.cursor_row,
            cursor_visible: snap.cursor_visible,
            cursor_shape: snap.cursor_shape,
            dirty_rows,
            modes: snap.modes,
            cwd: snap.cwd,
            scrollback_count: snap.scrollback_count,
            prompt_marks,
            images,
        }
    }
}

/// Shared terminal resize ownership & handoff state machine for both the GUI
/// multiplexer host (`src/editor/multiplexer_host.rs`) and headless daemon
/// (`src/multiplexer/daemon.rs`).
///
/// Tracks each participant's preferred `(cols, rows)` (`HOST_CLIENT_ID` for a
/// local desktop GUI pane, `client_id >= 1` for remote clients) and a recency
/// stack (`active_order`, most-recently-active at the back) so:
/// - Under [`TerminalResizePolicy::Active`], routine desktop GUI repaints do
///   NOT clobber an active remote client's resize; ownership hands back cleanly
///   when the desktop user resizes the pane or interacts locally, when another
///   client interacts/resizes, or when the active client unsubscribes/disconnects.
/// - Under [`TerminalResizePolicy::Smallest`], the minimum across all active
///   participants (including the visible desktop pane) is maintained, and
///   leaving restores the minimum of the remaining participants.
/// - Under [`TerminalResizePolicy::Host`], only the host GUI controls sizing.
#[derive(Debug, Default, Clone)]
pub struct TerminalResizeTracker {
    client_sizes: HashMap<ClientId, (u16, u16)>,
    /// Most recently active participant at the back.
    active_order: Vec<ClientId>,
}

impl TerminalResizeTracker {
    /// Seed the host GUI pane's known `(cols, rows)` without stealing ownership
    /// from any remote client that already claimed the terminal.
    pub fn seed_host_size(&mut self, cols: u16, rows: u16) {
        let size = (cols.max(1), rows.max(1));
        self.client_sizes.entry(HOST_CLIENT_ID).or_insert(size);
        if !self.active_order.contains(&HOST_CLIENT_ID) {
            if self.active_order.is_empty() {
                self.active_order.push(HOST_CLIENT_ID);
            } else {
                self.active_order.insert(0, HOST_CLIENT_ID);
            }
        }
    }

    /// The participant currently owning the PTY size under `Active` policy.
    pub fn active_owner(&self) -> Option<ClientId> {
        self.active_order.last().copied()
    }

    fn promote(&mut self, id: ClientId) {
        self.active_order.retain(|&x| x != id);
        self.active_order.push(id);
    }

    fn ensure_present_back_or_bottom(&mut self, id: ClientId) {
        if !self.active_order.contains(&id) {
            if self.active_order.is_empty() {
                self.active_order.push(id);
            } else {
                self.active_order.insert(0, id);
            }
        }
    }

    fn min_size(&self) -> Option<(u16, u16)> {
        if self.client_sizes.is_empty() {
            return None;
        }
        let min_c = self.client_sizes.values().map(|&(c, _)| c).min()?;
        let min_r = self.client_sizes.values().map(|&(_, r)| r).min()?;
        Some((min_c, min_r))
    }

    /// Compute the effective target PTY size for `policy` right now (used when
    /// the user changes `multiplexer-terminal-resize-policy` at runtime).
    pub fn current_target(&self, policy: TerminalResizePolicy) -> Option<(u16, u16)> {
        match policy {
            TerminalResizePolicy::Host => self.client_sizes.get(&HOST_CLIENT_ID).copied(),
            TerminalResizePolicy::Active => self
                .active_owner()
                .and_then(|id| self.client_sizes.get(&id).copied())
                .or_else(|| self.client_sizes.get(&HOST_CLIENT_ID).copied()),
            TerminalResizePolicy::Smallest => self.min_size(),
        }
    }

    /// Called on every desktop GUI layout/paint pass with the measured cell grid
    /// of the local terminal pane.
    ///
    /// Returns `Some((cols, rows))` ONLY when the PTY should actually be resized.
    pub fn on_host_fit(
        &mut self,
        policy: TerminalResizePolicy,
        cols: u16,
        rows: u16,
    ) -> Option<(u16, u16)> {
        let size = (cols.max(1), rows.max(1));
        let prev = self.client_sizes.insert(HOST_CLIENT_ID, size);
        let changed = prev != Some(size);

        match policy {
            TerminalResizePolicy::Host => {
                if changed || self.active_owner() != Some(HOST_CLIENT_ID) {
                    self.promote(HOST_CLIENT_ID);
                }
                Some(size)
            }
            TerminalResizePolicy::Active => {
                if !changed {
                    // Routine repaint with identical desktop dimensions: never
                    // clobber a remote client that currently owns the PTY.
                    return None;
                }
                if prev.is_none()
                    && self
                        .active_owner()
                        .is_some_and(|owner| owner != HOST_CLIENT_ID)
                {
                    // First measurement after a remote client already claimed
                    // ownership: remember the host size for handback without
                    // stealing ownership immediately.
                    self.ensure_present_back_or_bottom(HOST_CLIENT_ID);
                    return None;
                }
                self.promote(HOST_CLIENT_ID);
                Some(size)
            }
            TerminalResizePolicy::Smallest => {
                self.ensure_present_back_or_bottom(HOST_CLIENT_ID);
                if !changed {
                    return None;
                }
                self.min_size()
            }
        }
    }

    /// Called when the local desktop user interacts with the terminal (typing,
    /// pasting, clicking). Under `Active` policy, hands PTY sizing back to the
    /// desktop pane if a remote client currently owns it.
    pub fn on_host_interaction(&mut self, policy: TerminalResizePolicy) -> Option<(u16, u16)> {
        if policy != TerminalResizePolicy::Active {
            return None;
        }
        let host_size = *self.client_sizes.get(&HOST_CLIENT_ID)?;
        if self.active_owner() == Some(HOST_CLIENT_ID) {
            return None;
        }
        self.promote(HOST_CLIENT_ID);
        Some(host_size)
    }

    /// Called when a remote client sends `ClientMsg::TermResize`.
    pub fn on_remote_resize(
        &mut self,
        policy: TerminalResizePolicy,
        client_id: ClientId,
        cols: u16,
        rows: u16,
    ) -> Option<(u16, u16)> {
        let size = (cols.clamp(2, 500), rows.clamp(1, 200));
        self.client_sizes.insert(client_id, size);
        self.promote(client_id);
        match policy {
            TerminalResizePolicy::Host => None,
            TerminalResizePolicy::Active => Some(size),
            TerminalResizePolicy::Smallest => self.min_size(),
        }
    }

    /// Called when a remote client interacts with the terminal (key input,
    /// paste, mouse press, or focus gain). Under `Active` policy, reclaims PTY
    /// sizing for that client if it previously reported a size.
    pub fn on_remote_interaction(
        &mut self,
        policy: TerminalResizePolicy,
        client_id: ClientId,
    ) -> Option<(u16, u16)> {
        if policy != TerminalResizePolicy::Active {
            return None;
        }
        let client_size = *self.client_sizes.get(&client_id)?;
        if self.active_owner() == Some(client_id) {
            return None;
        }
        self.promote(client_id);
        Some(client_size)
    }

    /// Called when a remote client unsubscribes from this terminal or
    /// disconnects from the session.
    pub fn on_remote_leave(
        &mut self,
        policy: TerminalResizePolicy,
        client_id: ClientId,
    ) -> Option<(u16, u16)> {
        let was_active = self.active_owner() == Some(client_id);
        let removed = self.client_sizes.remove(&client_id).is_some();
        self.active_order.retain(|&id| id != client_id);
        if !removed {
            return None;
        }
        match policy {
            TerminalResizePolicy::Host => None,
            TerminalResizePolicy::Active => {
                if was_active {
                    self.current_target(TerminalResizePolicy::Active)
                } else {
                    None
                }
            }
            TerminalResizePolicy::Smallest => self.min_size(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_mouse_and_cursor_shape_round_trip() {
        let modes = TerminalModes {
            application_cursor_keys: true,
            application_keypad: true,
            bracketed_paste: true,
            focus_events: true,
            alternate_screen: true,
            mouse_tracking: MouseTrackingMode::ButtonEvent,
            mouse_encoding: MouseEncoding::Sgr,
            ..Default::default()
        };
        let kitty = KittyKeyboardFlags::DISAMBIGUATE.union(KittyKeyboardFlags::REPORT_ALL_KEYS);

        let wire = wire_modes_from_rustty(modes, kitty);
        let (back_modes, back_kitty) = rustty_modes_from_wire(wire);
        assert!(back_modes.application_cursor_keys);
        assert!(back_modes.application_keypad);
        assert!(back_modes.bracketed_paste);
        assert!(back_modes.focus_events);
        assert!(back_modes.alternate_screen);
        assert_eq!(back_modes.mouse_tracking, MouseTrackingMode::ButtonEvent);
        assert_eq!(back_modes.mouse_encoding, MouseEncoding::Sgr);
        assert_eq!(back_kitty, kitty);

        for btn in [
            MouseButton::Left,
            MouseButton::Middle,
            MouseButton::Right,
            MouseButton::WheelUp,
            MouseButton::WheelDown,
            MouseButton::Release,
        ] {
            for kind in [
                MouseEventKind::Press,
                MouseEventKind::Release,
                MouseEventKind::Move,
            ] {
                let mods = KeyModifiers::SHIFT.union(KeyModifiers::CONTROL);
                let (b, k, m) = rustty_mouse_to_wire(btn, kind, mods);
                assert_eq!(wire_mouse_to_rustty(b, k, m), Some((btn, kind, mods)));
            }
        }
        assert!(wire_mouse_to_rustty(99, 0, 0).is_none());

        for shape in [CursorShape::Block, CursorShape::Underline, CursorShape::Bar] {
            assert_eq!(u8_to_cursor_shape(cursor_shape_to_u8(shape)), shape);
        }
    }

    #[test]
    fn resize_tracker_active_handoff_prevents_desktop_clobber() {
        let mut tracker = TerminalResizeTracker::default();
        let policy = TerminalResizePolicy::Active;

        // Desktop pane starts at 120x40.
        tracker.seed_host_size(120, 40);
        assert_eq!(tracker.active_owner(), Some(HOST_CLIENT_ID));

        // iOS client connects and resizes to 48x22.
        assert_eq!(tracker.on_remote_resize(policy, 1, 48, 22), Some((48, 22)));
        assert_eq!(tracker.active_owner(), Some(1));

        // Routine desktop GUI repaints at unchanged 120x40 MUST NOT clobber 48x22.
        assert_eq!(tracker.on_host_fit(policy, 120, 40), None);
        assert_eq!(tracker.active_owner(), Some(1));

        // Desktop user interacts locally (types/clicks) -> hands back to 120x40.
        assert_eq!(tracker.on_host_interaction(policy), Some((120, 40)));
        assert_eq!(tracker.active_owner(), Some(HOST_CLIENT_ID));
        // Repeated local interaction while already active is a no-op.
        assert_eq!(tracker.on_host_interaction(policy), None);

        // Remote client types/focuses -> reclaims 48x22 without needing a new TermResize.
        assert_eq!(tracker.on_remote_interaction(policy, 1), Some((48, 22)));
        assert_eq!(tracker.active_owner(), Some(1));

        // User resizes the desktop window/pane to 100x35 -> desktop reclaims 100x35.
        assert_eq!(tracker.on_host_fit(policy, 100, 35), Some((100, 35)));
        assert_eq!(tracker.active_owner(), Some(HOST_CLIENT_ID));

        // Second remote client resizes to 60x24 -> active owner = 2; remote 1 interacts -> 48x22.
        assert_eq!(tracker.on_remote_resize(policy, 2, 60, 24), Some((60, 24)));
        assert_eq!(tracker.on_remote_interaction(policy, 1), Some((48, 22)));

        // Client 1 leaves -> falls back to next most recent active participant (client 2: 60x24).
        assert_eq!(tracker.on_remote_leave(policy, 1), Some((60, 24)));
        assert_eq!(tracker.active_owner(), Some(2));

        // Client 2 leaves -> falls back to desktop host (100x35).
        assert_eq!(tracker.on_remote_leave(policy, 2), Some((100, 35)));
        assert_eq!(tracker.active_owner(), Some(HOST_CLIENT_ID));
    }

    #[test]
    fn resize_tracker_first_host_paint_does_not_steal_remote_owner() {
        let mut tracker = TerminalResizeTracker::default();
        let policy = TerminalResizePolicy::Active;

        // Remote client spawns & resizes terminal before desktop pane ever renders it.
        assert_eq!(tracker.on_remote_resize(policy, 5, 50, 20), Some((50, 20)));
        // First desktop paint records host size (120x40) without stealing ownership.
        assert_eq!(tracker.on_host_fit(policy, 120, 40), None);
        assert_eq!(tracker.active_owner(), Some(5));
        // When remote client leaves, desktop size is ready for handback.
        assert_eq!(tracker.on_remote_leave(policy, 5), Some((120, 40)));
    }

    #[test]
    fn resize_tracker_smallest_and_host_policies() {
        let mut tracker = TerminalResizeTracker::default();
        tracker.seed_host_size(120, 40);

        // Smallest: min of desktop (120x40) and iPhone (48x22) -> 48x22.
        assert_eq!(
            tracker.on_remote_resize(TerminalResizePolicy::Smallest, 1, 48, 22),
            Some((48, 22))
        );
        // Unchanged desktop repaint does not resize.
        assert_eq!(
            tracker.on_host_fit(TerminalResizePolicy::Smallest, 120, 40),
            None
        );
        // Desktop shrinks narrower than iPhone -> 40x22.
        assert_eq!(
            tracker.on_host_fit(TerminalResizePolicy::Smallest, 40, 30),
            Some((40, 22))
        );
        // iPhone leaves -> restores to desktop's 40x30.
        assert_eq!(
            tracker.on_remote_leave(TerminalResizePolicy::Smallest, 1),
            Some((40, 30))
        );

        // Host policy ignores remote resize and follows host.
        assert_eq!(
            tracker.on_remote_resize(TerminalResizePolicy::Host, 2, 30, 10),
            None
        );
        assert_eq!(
            tracker.current_target(TerminalResizePolicy::Host),
            Some((40, 30))
        );
    }
}
