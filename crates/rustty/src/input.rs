//! Kitty Keyboard Protocol stack and VT / xterm / Kitty input encoder (keyboard, mouse,
//! bracketed paste, focus, and Mode 2048 in-band resize).

use crate::flags::define_flags;
use crate::modes::{MouseEncoding, MouseTrackingMode, TerminalModes};

define_flags! {
    /// Kitty Keyboard Protocol progressive enhancement flags (`CSI > flags u`).
    pub struct KittyKeyboardFlags(u8) {
        /// Disambiguate escape codes (`CSI code ; mods u`).
        const DISAMBIGUATE = 1 << 0;
        /// Report key event types (press=1, repeat=2, release=3).
        const REPORT_EVENT_TYPES = 1 << 1;
        /// Report alternate keys (shifted key, base layout key).
        const REPORT_ALTERNATE_KEYS = 1 << 2;
        /// Report all keys (including plain text keys) as CSI u escape codes.
        const REPORT_ALL_KEYS = 1 << 3;
        /// Report associated UTF-8 text codepoints alongside CSI u.
        const REPORT_ASSOCIATED_TEXT = 1 << 4;
    }
}

/// Per-screen Kitty Keyboard Protocol flag stack.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KittyKeyboardStack {
    stack: Vec<KittyKeyboardFlags>,
}

impl KittyKeyboardStack {
    const MAX_DEPTH: usize = 32;

    pub fn new() -> Self {
        Self { stack: Vec::new() }
    }

    pub fn current(&self) -> KittyKeyboardFlags {
        self.stack
            .last()
            .copied()
            .unwrap_or(KittyKeyboardFlags::EMPTY)
    }

    pub fn push(&mut self, flags: KittyKeyboardFlags) {
        if self.stack.len() >= Self::MAX_DEPTH {
            self.stack.remove(0);
        }
        self.stack.push(flags);
    }

    pub fn pop(&mut self, count: usize) {
        let n = count.max(1).min(self.stack.len());
        let new_len = self.stack.len() - n;
        self.stack.truncate(new_len);
    }

    /// Implements `CSI = flags ; mode u`: mode 1 = replace, 2 = OR-in, 3 = clear bits.
    pub fn set(&mut self, flags: KittyKeyboardFlags, mode: usize) {
        let cur = self.current();
        let next = match mode {
            2 => cur.union(flags),
            3 => cur.difference(flags),
            _ => flags,
        };
        if let Some(top) = self.stack.last_mut() {
            *top = next;
        } else {
            self.stack.push(next);
        }
    }

    pub fn reset(&mut self) {
        self.stack.clear();
    }
}

define_flags! {
    /// Modifier keys for terminal input encoding (Kitty Keyboard Protocol bit positions).
    pub struct KeyModifiers(u8) {
        const SHIFT = 1 << 0;
        const ALT = 1 << 1;
        const CONTROL = 1 << 2;
        const SUPER = 1 << 3;
        const HYPER = 1 << 4;
        const META = 1 << 5;
        const CAPS_LOCK = 1 << 6;
        const NUM_LOCK = 1 << 7;
    }
}

impl KeyModifiers {
    /// 1-based Kitty wire modifier value (`1 + bitmask`, `1..=256`).
    #[inline(always)]
    pub const fn xterm_code(self) -> u16 {
        1 + (self.bits() as u16)
    }

    /// 1-based legacy xterm modifier value (`SHIFT`/`ALT`/`CONTROL`/`SUPER` only, `1..=16`).
    #[inline(always)]
    pub const fn legacy_xterm_code(self) -> u8 {
        1 + (self.bits() & 0x0F)
    }

    /// Mask containing only primary modifier keys (excluding lock states).
    #[inline(always)]
    pub const fn without_locks(self) -> Self {
        Self::from_bits(self.bits() & !(Self::CAPS_LOCK.bits() | Self::NUM_LOCK.bits()))
    }
}

/// Key event lifecycle stage (used by Kitty Keyboard Protocol `REPORT_EVENT_TYPES`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KeyEventType {
    #[default]
    Press = 1,
    Repeat = 2,
    Release = 3,
}

/// Logical terminal key identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalKey {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    /// F1..=F35
    F(u8),
}

/// High-level keyboard event passed from a UI frontend to [`InputEncoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: TerminalKey,
    pub modifiers: KeyModifiers,
    pub event_type: KeyEventType,
    pub text: Option<String>,
    /// Shifted Unicode scalar when `SHIFT` changed the key (Kitty `REPORT_ALTERNATE_KEYS`).
    pub shifted_key: Option<char>,
    /// Base PC-101 layout key when using a non-Latin layout (Kitty `REPORT_ALTERNATE_KEYS`).
    pub base_layout_key: Option<char>,
}

impl KeyEvent {
    pub fn new(key: TerminalKey, modifiers: KeyModifiers) -> Self {
        Self {
            key,
            modifiers,
            event_type: KeyEventType::Press,
            text: None,
            shifted_key: None,
            base_layout_key: None,
        }
    }

    pub fn with_event_type(mut self, event_type: KeyEventType) -> Self {
        self.event_type = event_type;
        self
    }

    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn with_shifted_key(mut self, shifted: char) -> Self {
        self.shifted_key = Some(shifted);
        self
    }

    pub fn with_base_layout_key(mut self, base: char) -> Self {
        self.base_layout_key = Some(base);
        self
    }
}

/// Mouse button identifier for X10 / SGR 1006 mouse encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
    Release = 3,
    WheelUp = 64,
    WheelDown = 65,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseEventKind {
    Press,
    Release,
    Move,
}

/// Encodes keyboard, mouse, paste, focus, and resize events into VT/xterm/Kitty byte sequences.
pub struct InputEncoder;

impl InputEncoder {
    /// Encodes a [`KeyEvent`] respecting Kitty Keyboard Protocol flags and `DECCKM` application
    /// cursor mode.
    pub fn encode_key(
        event: &KeyEvent,
        modes: &TerminalModes,
        kitty_flags: KittyKeyboardFlags,
    ) -> Vec<u8> {
        if event.event_type == KeyEventType::Release
            && !kitty_flags.contains(KittyKeyboardFlags::REPORT_EVENT_TYPES)
        {
            return Vec::new();
        }

        if !kitty_flags.is_empty()
            && let Some(bytes) = Self::encode_kitty_key(event, kitty_flags)
        {
            return bytes;
        }
        Self::encode_legacy_key(event, modes)
    }

    fn encode_kitty_key(event: &KeyEvent, flags: KittyKeyboardFlags) -> Option<Vec<u8>> {
        let want_events = flags.contains(KittyKeyboardFlags::REPORT_EVENT_TYPES);
        let want_alt = flags.contains(KittyKeyboardFlags::REPORT_ALTERNATE_KEYS);
        let want_all = flags.contains(KittyKeyboardFlags::REPORT_ALL_KEYS);
        let want_text = flags.contains(KittyKeyboardFlags::REPORT_ASSOCIATED_TEXT);
        let has_mods = !event.modifiers.is_empty();
        let has_primary_mods = !event.modifiers.without_locks().is_empty();
        let needs_event_suffix = want_events && event.event_type != KeyEventType::Press;

        let mod_code = event.modifiers.xterm_code();
        let format_mod_param = |seq: &mut String| {
            seq.push(';');
            seq.push_str(&mod_code.to_string());
            if needs_event_suffix {
                seq.push(':');
                seq.push_str(&(event.event_type as u8).to_string());
            }
        };

        let csi_u = |codepoint: u32,
                     shifted: Option<char>,
                     base: Option<char>,
                     associated_text: Option<&str>|
         -> Vec<u8> {
            let mut seq = format!("\x1b[{codepoint}");
            if want_alt {
                let shifted_cp = shifted
                    .filter(|_| event.modifiers.contains(KeyModifiers::SHIFT))
                    .map(|c| c as u32)
                    .filter(|&cp| cp != codepoint);
                let base_cp = base.map(|c| c as u32).filter(|&cp| cp != codepoint);
                match (shifted_cp, base_cp) {
                    (Some(s), Some(b)) => {
                        seq.push(':');
                        seq.push_str(&s.to_string());
                        seq.push(':');
                        seq.push_str(&b.to_string());
                    }
                    (Some(s), None) => {
                        seq.push(':');
                        seq.push_str(&s.to_string());
                    }
                    (None, Some(b)) => {
                        seq.push_str("::");
                        seq.push_str(&b.to_string());
                    }
                    (None, None) => {}
                }
            }
            let emit_mods = has_mods
                || needs_event_suffix
                || (want_text && associated_text.is_some_and(|t| !t.is_empty()));
            if emit_mods {
                format_mod_param(&mut seq);
            }
            if want_text
                && let Some(txt) = associated_text
                && !txt.is_empty()
                && event.event_type != KeyEventType::Release
            {
                let cps: Vec<String> = txt.chars().map(|c| (c as u32).to_string()).collect();
                seq.push(';');
                seq.push_str(&cps.join(":"));
            }
            seq.push('u');
            seq.into_bytes()
        };

        let csi_letter = |letter: char| -> Option<Vec<u8>> {
            if !has_mods && !needs_event_suffix {
                return None;
            }
            let mut seq = String::from("\x1b[1");
            format_mod_param(&mut seq);
            seq.push(letter);
            Some(seq.into_bytes())
        };

        let csi_tilde = |code: u8| -> Option<Vec<u8>> {
            if !has_mods && !needs_event_suffix {
                return None;
            }
            let mut seq = format!("\x1b[{code}");
            format_mod_param(&mut seq);
            seq.push('~');
            Some(seq.into_bytes())
        };

        match event.key {
            TerminalKey::Escape => Some(csi_u(27, None, None, None)),
            TerminalKey::Enter if has_primary_mods || want_all || needs_event_suffix => {
                Some(csi_u(13, None, None, None))
            }
            TerminalKey::Tab if has_primary_mods || want_all || needs_event_suffix => {
                Some(csi_u(9, None, None, None))
            }
            TerminalKey::Backspace if has_primary_mods || want_all || needs_event_suffix => {
                Some(csi_u(127, None, None, None))
            }
            TerminalKey::Up => csi_letter('A'),
            TerminalKey::Down => csi_letter('B'),
            TerminalKey::Right => csi_letter('C'),
            TerminalKey::Left => csi_letter('D'),
            TerminalKey::Home => csi_letter('H'),
            TerminalKey::End => csi_letter('F'),
            TerminalKey::Insert => csi_tilde(2),
            TerminalKey::Delete => csi_tilde(3),
            TerminalKey::PageUp => csi_tilde(5),
            TerminalKey::PageDown => csi_tilde(6),
            TerminalKey::F(n) => match n {
                1 => csi_letter('P'),
                2 => csi_letter('Q'),
                // Per Kitty spec, F3 uses CSI 13 ~ when modified/event-typed to avoid
                // colliding with CPR (`CSI row ; col R`).
                3 => csi_tilde(13),
                4 => csi_letter('S'),
                5 => csi_tilde(15),
                6 => csi_tilde(17),
                7 => csi_tilde(18),
                8 => csi_tilde(19),
                9 => csi_tilde(20),
                10 => csi_tilde(21),
                11 => csi_tilde(23),
                12 => csi_tilde(24),
                13..=35 => Some(csi_u(57376 + u32::from(n - 13), None, None, None)),
                _ => None,
            },
            TerminalKey::Char(ch) => {
                let non_shift = event
                    .modifiers
                    .without_locks()
                    .difference(KeyModifiers::SHIFT);
                if !non_shift.is_empty() || want_all || needs_event_suffix {
                    let fallback = ch.to_string();
                    let assoc = event.text.as_deref().unwrap_or(fallback.as_str());
                    Some(csi_u(
                        ch as u32,
                        event.shifted_key,
                        event.base_layout_key,
                        Some(assoc),
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn encode_legacy_key(event: &KeyEvent, modes: &TerminalModes) -> Vec<u8> {
        let mods = event.modifiers.without_locks();
        let mod_code = mods.legacy_xterm_code();
        let has_mods = mod_code > 1;

        // xterm `modifyOtherKeys` (`CSI > 4 ; m`) fallback when Kitty Keyboard is inactive.
        if modes.modify_other_keys > 0
            && has_mods
            && let Some(bytes) = Self::encode_modify_other_keys(event, modes.modify_other_keys)
        {
            return bytes;
        }

        let encode_cursor = |letter: char| -> Vec<u8> {
            if has_mods {
                format!("\x1b[1;{mod_code}{letter}").into_bytes()
            } else if modes.application_cursor_keys {
                format!("\x1bO{letter}").into_bytes()
            } else {
                format!("\x1b[{letter}").into_bytes()
            }
        };

        let encode_tilde = |code: u8| -> Vec<u8> {
            if has_mods {
                format!("\x1b[{code};{mod_code}~").into_bytes()
            } else {
                format!("\x1b[{code}~").into_bytes()
            }
        };

        match event.key {
            TerminalKey::Enter => vec![b'\r'],
            TerminalKey::Tab => {
                if mods.contains(KeyModifiers::SHIFT) {
                    b"\x1b[Z".to_vec()
                } else {
                    vec![b'\t']
                }
            }
            TerminalKey::Backspace => {
                if mods.contains(KeyModifiers::ALT) {
                    vec![0x1B, 0x7F]
                } else if mods.contains(KeyModifiers::CONTROL) {
                    vec![0x08]
                } else {
                    vec![0x7F]
                }
            }
            TerminalKey::Escape => vec![0x1B],
            TerminalKey::Up => encode_cursor('A'),
            TerminalKey::Down => encode_cursor('B'),
            TerminalKey::Right => encode_cursor('C'),
            TerminalKey::Left => encode_cursor('D'),
            TerminalKey::Home => encode_cursor('H'),
            TerminalKey::End => encode_cursor('F'),
            TerminalKey::Insert => encode_tilde(2),
            TerminalKey::Delete => encode_tilde(3),
            TerminalKey::PageUp => encode_tilde(5),
            TerminalKey::PageDown => encode_tilde(6),
            TerminalKey::F(n) => match n {
                1 => {
                    if has_mods {
                        format!("\x1b[1;{mod_code}P").into_bytes()
                    } else {
                        b"\x1bOP".to_vec()
                    }
                }
                2 => {
                    if has_mods {
                        format!("\x1b[1;{mod_code}Q").into_bytes()
                    } else {
                        b"\x1bOQ".to_vec()
                    }
                }
                3 => {
                    if has_mods {
                        format!("\x1b[1;{mod_code}R").into_bytes()
                    } else {
                        b"\x1bOR".to_vec()
                    }
                }
                4 => {
                    if has_mods {
                        format!("\x1b[1;{mod_code}S").into_bytes()
                    } else {
                        b"\x1bOS".to_vec()
                    }
                }
                5 => encode_tilde(15),
                6 => encode_tilde(17),
                7 => encode_tilde(18),
                8 => encode_tilde(19),
                9 => encode_tilde(20),
                10 => encode_tilde(21),
                11 => encode_tilde(23),
                12 => encode_tilde(24),
                _ => Vec::new(),
            },
            TerminalKey::Char(ch) => {
                let mut out = Vec::new();
                if mods.contains(KeyModifiers::ALT) {
                    out.push(0x1B);
                }
                if mods.contains(KeyModifiers::CONTROL) {
                    let v = ch as u32;
                    if (0x61..=0x7A).contains(&v) {
                        out.push((v - 0x60) as u8);
                    } else if (0x40..=0x5F).contains(&v) {
                        out.push((v - 0x40) as u8);
                    } else if v == 0x20 {
                        out.push(0x00);
                    } else if v == 0x2F {
                        out.push(0x1F);
                    } else {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                } else if let Some(txt) = event.text.as_deref()
                    && !txt.is_empty()
                {
                    out.extend_from_slice(txt.as_bytes());
                } else {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                out
            }
        }
    }

    /// Encodes a mouse event (0-based `col`, `row`) if the active mouse tracking mode requests it.
    pub fn encode_mouse(
        button: MouseButton,
        kind: MouseEventKind,
        col: usize,
        row: usize,
        modifiers: KeyModifiers,
        modes: &TerminalModes,
    ) -> Vec<u8> {
        Self::encode_mouse_with_pixels(button, kind, col, row, None, None, modifiers, modes)
    }

    /// Encodes a mouse event with optional 0-based viewport pixel coordinates `(pixel_x, pixel_y)`.
    /// When Mode 1016 (`sgr_pixel_mouse`) is enabled, emits SGR pixel coordinates (`1`-based);
    /// otherwise falls back to SGR 1006 / X10 cell coordinates.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse_with_pixels(
        button: MouseButton,
        kind: MouseEventKind,
        col: usize,
        row: usize,
        pixel_x: Option<usize>,
        pixel_y: Option<usize>,
        modifiers: KeyModifiers,
        modes: &TerminalModes,
    ) -> Vec<u8> {
        match modes.mouse_tracking {
            MouseTrackingMode::None => return Vec::new(),
            MouseTrackingMode::X10 if kind != MouseEventKind::Press => return Vec::new(),
            MouseTrackingMode::Normal
                if !matches!(kind, MouseEventKind::Press | MouseEventKind::Release) =>
            {
                return Vec::new();
            }
            _ => {}
        }

        let mut cb = button as u8;
        if kind == MouseEventKind::Move {
            cb |= 32;
        }
        if modifiers.contains(KeyModifiers::SHIFT) {
            cb |= 4;
        }
        if modifiers.contains(KeyModifiers::ALT) {
            cb |= 8;
        }
        if modifiers.contains(KeyModifiers::CONTROL) {
            cb |= 16;
        }

        if modes.sgr_pixel_mouse {
            let px = pixel_x.unwrap_or(col).saturating_add(1);
            let py = pixel_y.unwrap_or(row).saturating_add(1);
            let suffix = if kind == MouseEventKind::Release {
                'm'
            } else {
                'M'
            };
            return format!("\x1b[<{cb};{px};{py}{suffix}").into_bytes();
        }

        let x = col.saturating_add(1);
        let y = row.saturating_add(1);

        match modes.mouse_encoding {
            MouseEncoding::Sgr => {
                let suffix = if kind == MouseEventKind::Release {
                    'm'
                } else {
                    'M'
                };
                format!("\x1b[<{cb};{x};{y}{suffix}").into_bytes()
            }
            MouseEncoding::X10 => {
                if x > 223 || y > 223 {
                    return Vec::new();
                }
                let code = if kind == MouseEventKind::Release {
                    3
                } else {
                    cb
                };
                vec![0x1B, 0x5B, 0x4D, code + 32, (x as u8) + 32, (y as u8) + 32]
            }
        }
    }

    /// Encodes wheel scrolling on the alternate screen as Up/Down arrow keys when Mode 1007
    /// (`alternate_scroll`) is enabled and mouse tracking is inactive. `lines > 0` scrolls up.
    pub fn encode_alternate_scroll(lines: i32, modes: &TerminalModes) -> Vec<u8> {
        if lines == 0
            || !modes.alternate_screen
            || !modes.alternate_scroll
            || modes.mouse_tracking != MouseTrackingMode::None
        {
            return Vec::new();
        }
        let seq: &[u8] = match (lines > 0, modes.application_cursor_keys) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        let steps = lines.unsigned_abs().min(32) as usize;
        let mut out = Vec::with_capacity(seq.len() * steps);
        for _ in 0..steps {
            out.extend_from_slice(seq);
        }
        out
    }

    /// Encodes pasted text, wrapping in `CSI 200~ ... CSI 201~` if bracketed paste mode (`2004`)
    /// is enabled (stripping any embedded end-marker to prevent escape injection).
    pub fn encode_paste(text: &str, modes: &TerminalModes) -> Vec<u8> {
        if modes.bracketed_paste {
            // Strip repeatedly so nested patterns like `\x1b\x1b[201~[201~` cannot
            // collapse into a fresh `\x1b[201~` end-marker after a single pass.
            let mut sanitized = text.to_string();
            while sanitized.contains("\x1b[201~") {
                sanitized = sanitized.replace("\x1b[201~", "");
            }
            format!("\x1b[200~{sanitized}\x1b[201~").into_bytes()
        } else {
            text.as_bytes().to_vec()
        }
    }

    /// Encodes focus in/out (`CSI I` / `CSI O`) when Mode 1004 is enabled.
    pub fn encode_focus(focused: bool, modes: &TerminalModes) -> Vec<u8> {
        if !modes.focus_events {
            return Vec::new();
        }
        if focused {
            b"\x1b[I".to_vec()
        } else {
            b"\x1b[O".to_vec()
        }
    }

    fn encode_modify_other_keys(event: &KeyEvent, level: u8) -> Option<Vec<u8>> {
        let mods = event.modifiers.without_locks();
        let mod_code = mods.legacy_xterm_code();
        let non_shift = mods.difference(KeyModifiers::SHIFT);
        match event.key {
            TerminalKey::Enter if !mods.is_empty() => {
                Some(format!("\x1b[27;{mod_code};13~").into_bytes())
            }
            TerminalKey::Tab if !non_shift.is_empty() => {
                Some(format!("\x1b[27;{mod_code};9~").into_bytes())
            }
            TerminalKey::Escape if !mods.is_empty() => {
                Some(format!("\x1b[27;{mod_code};27~").into_bytes())
            }
            TerminalKey::Backspace if level >= 2 && !mods.is_empty() => {
                Some(format!("\x1b[27;{mod_code};127~").into_bytes())
            }
            TerminalKey::Char(ch) if !non_shift.is_empty() => {
                if level >= 2
                    || (mods.contains(KeyModifiers::CONTROL) && mods.contains(KeyModifiers::SHIFT))
                    || (mods.contains(KeyModifiers::CONTROL) && !ch.is_ascii_alphabetic())
                {
                    Some(format!("\x1b[27;{mod_code};{}~", ch as u32).into_bytes())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Encodes a DECSET 2031 color scheme update notification (`CSI ? 997 ; 1/2 n`).
    pub fn encode_color_scheme(is_dark: bool, modes: &TerminalModes) -> Vec<u8> {
        if !modes.color_scheme_updates {
            return Vec::new();
        }
        let code = if is_dark { 1 } else { 2 };
        format!("\x1b[?997;{code}n").into_bytes()
    }

    /// Encodes Mode 2048 in-band resize notification (`CSI 48 ; rows ; cols ; pxH ; pxW t`).
    pub fn encode_in_band_resize(
        rows: usize,
        cols: usize,
        pixel_height: usize,
        pixel_width: usize,
        modes: &TerminalModes,
    ) -> Vec<u8> {
        if !modes.in_band_resize {
            return Vec::new();
        }
        format!("\x1b[48;{rows};{cols};{pixel_height};{pixel_width}t").into_bytes()
    }
}
