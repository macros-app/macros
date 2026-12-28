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
    /// Modifier keys for terminal input encoding.
    pub struct KeyModifiers(u8) {
        const SHIFT = 1 << 0;
        const ALT = 1 << 1;
        const CONTROL = 1 << 2;
        const SUPER = 1 << 3;
    }
}

impl KeyModifiers {
    /// 1-based xterm / Kitty wire modifier value (`1 + bitmask`).
    #[inline(always)]
    pub const fn xterm_code(self) -> u8 {
        1 + self.bits()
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
    /// F1..=F12
    F(u8),
}

/// High-level keyboard event passed from a UI frontend to [`InputEncoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: TerminalKey,
    pub modifiers: KeyModifiers,
    pub event_type: KeyEventType,
    pub text: Option<String>,
}

impl KeyEvent {
    pub fn new(key: TerminalKey, modifiers: KeyModifiers) -> Self {
        Self {
            key,
            modifiers,
            event_type: KeyEventType::Press,
            text: None,
        }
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
        let want_all = flags.contains(KittyKeyboardFlags::REPORT_ALL_KEYS);
        let want_text = flags.contains(KittyKeyboardFlags::REPORT_ASSOCIATED_TEXT);
        let has_mods = !event.modifiers.is_empty();
        let needs_event_suffix = want_events && event.event_type != KeyEventType::Press;

        let csi_u = |codepoint: u32, associated_text: Option<&str>| -> Vec<u8> {
            let mut seq = format!("\x1b[{codepoint}");
            let mod_code = event.modifiers.xterm_code();
            let emit_mods = has_mods
                || needs_event_suffix
                || (want_text && associated_text.is_some_and(|t| !t.is_empty()));
            if emit_mods {
                seq.push(';');
                seq.push_str(&mod_code.to_string());
                if needs_event_suffix {
                    seq.push(':');
                    seq.push_str(&(event.event_type as u8).to_string());
                }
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

        match event.key {
            TerminalKey::Escape => Some(csi_u(27, None)),
            TerminalKey::Enter if has_mods || want_all || needs_event_suffix => {
                Some(csi_u(13, None))
            }
            TerminalKey::Tab if has_mods || want_all || needs_event_suffix => Some(csi_u(9, None)),
            TerminalKey::Backspace if has_mods || want_all || needs_event_suffix => {
                Some(csi_u(127, None))
            }
            TerminalKey::Char(ch) => {
                let non_shift = event.modifiers.difference(KeyModifiers::SHIFT);
                if !non_shift.is_empty() || want_all || needs_event_suffix {
                    let fallback = ch.to_string();
                    let assoc = event.text.as_deref().unwrap_or(fallback.as_str());
                    Some(csi_u(ch as u32, Some(assoc)))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn encode_legacy_key(event: &KeyEvent, modes: &TerminalModes) -> Vec<u8> {
        let mods = event.modifiers;
        let mod_code = mods.xterm_code();
        let has_mods = !mods.is_empty();

        // xterm `modifyOtherKeys` (`CSI > 4 ; m`) fallback when Kitty Keyboard is inactive.
        if modes.modify_other_keys > 0 && has_mods {
            if let Some(bytes) = Self::encode_modify_other_keys(event, modes.modify_other_keys) {
                return bytes;
            }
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
        let mods = event.modifiers;
        let mod_code = mods.xterm_code();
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
