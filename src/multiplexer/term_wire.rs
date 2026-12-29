//! Shared terminal wire-protocol adapters between `rustty` and `multiplexer-protocol`.
//!
//! Used by both the GUI multiplexer host (`src/editor/multiplexer_host.rs`),
//! the headless daemon (`src/multiplexer/daemon.rs`), and the remote terminal
//! client (`src/editor/multiplexer_client.rs`) so color palette fidelity,
//! keyboard/mouse modes, OSC 133 prompt marks, Kitty Graphics images, and link
//! targets stay in lockstep with zero duplication.

use std::path::PathBuf;

use rustty::{
    CellFlags, CursorShape, KeyModifiers, KittyKeyboardFlags, MouseButton, MouseEncoding,
    MouseEventKind, MouseTrackingMode, PromptMark, StyleFlags, TerminalColor, TerminalModes,
    TerminalRgb, TerminalSnapshot, UnderlineStyle,
};
use sha2::Digest as _;

use crate::terminal::{TermLinkTarget, encode_kitty_image_png};

use super::protocol::{
    WireTermImagePlacement, WireTermLinkTarget, WireTermModes, WireTermPromptMark, WireTermRow,
    WireTermRun, WireTermSnapshot,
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
}
