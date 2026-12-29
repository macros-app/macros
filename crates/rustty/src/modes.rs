//! ANSI and DEC private modes supported by Rustty (matching Ghostty and Swiftty).

use crate::bidi::BidiDirection;

/// Active mouse reporting mode set via DECSET `9`/`1000`/`1002`/`1003`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseTrackingMode {
    #[default]
    None,
    /// Mode 9: button press only.
    X10,
    /// Mode 1000: press + release.
    Normal,
    /// Mode 1002: press + release + drag.
    ButtonEvent,
    /// Mode 1003: all motion.
    AnyEvent,
}

/// Mouse report wire format (`1006` SGR preferred by modern apps).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseEncoding {
    #[default]
    X10,
    /// Mode 1006 SGR encoding.
    Sgr,
}

/// Complete set of ANSI and DEC private modes supported by Rustty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalModes {
    /// ANSI Mode 4 (`IRM`): insert mode vs replace mode.
    pub insert_mode: bool,
    /// ANSI Mode 8 (`BI`): implicit Unicode UAX #9 Bidirectional reordering mode.
    pub bidi_implicit_mode: bool,
    /// ANSI Mode 20 (`LNM`): linefeed/newline mode.
    pub line_feed_new_line_mode: bool,

    /// DECSET 1 (`DECCKM`): application cursor keys (`ESC O A` vs `ESC [ A`).
    pub application_cursor_keys: bool,
    /// DECSET 5 (`DECSCNM`): reverse video (swaps default/resolved screen foreground & background).
    pub reverse_video: bool,
    /// DECSET 6 (`DECOM`): origin mode (cursor relative to scroll margins).
    pub origin_mode: bool,
    /// DECSET 7 (`DECAWM`): auto-wrap at right margin.
    pub auto_wrap: bool,
    /// DECSET 12: blinking cursor.
    pub cursor_blink: bool,
    /// DECSET 25 (`DECTCEM`): cursor visibility.
    pub cursor_visible: bool,
    /// DECSET 45: xterm reverse wraparound on backspace (`BS`) across soft-wrapped lines.
    pub reverse_wraparound: bool,
    /// DECSET 69 (`DECLRMM`): left/right margin mode (`DECSLRM`).
    pub left_right_margin_mode: bool,
    /// DECSET 80 (`DECSDM`): Sixel display scrolling mode (`true` = scroll, `false` = home cursor).
    pub sixel_scrolling: bool,
    /// DECSET 47 / 1047 / 1049: alternate screen buffer active.
    pub alternate_screen: bool,
    /// DECSET 1004: report focus in/out (`CSI I` / `CSI O`).
    pub focus_events: bool,
    /// DECSET 1007: alternate scroll mode (wheel sends Up/Down arrows on alternate screen).
    pub alternate_scroll: bool,
    /// DECSET 1016: SGR-pixel mouse coordinate reporting.
    pub sgr_pixel_mouse: bool,
    /// DECSET 1070: use private color registers for each Sixel graphic.
    pub sixel_private_color_registers: bool,
    /// DECSET 2004: bracketed paste (`CSI 200~` ... `CSI 201~`).
    pub bracketed_paste: bool,
    /// DECSET 2026: Synchronized Output (BSU/ESU — renderer freezes frame updates until reset).
    pub synchronized_output: bool,
    /// DECSET 2027: Unicode grapheme cluster mode.
    pub grapheme_cluster_mode: bool,
    /// DECSET 2031: color scheme (dark/light) update notifications.
    pub color_scheme_updates: bool,
    /// DECSET 2048: In-band terminal resize notifications (`CSI 48 ; rows ; cols ; pxH ; pxW t`).
    pub in_band_resize: bool,
    /// DECSET 2501: auto-detect BiDi paragraph base direction from first strong character.
    pub bidi_auto_direction: bool,
    /// Explicit / auto BiDi base direction set via ECMA-48 `SPD` (`CSI ... SP S`) or `SCP` (`CSI ... SP k`).
    pub bidi_base_direction: BidiDirection,
    /// DECSET 8452: position cursor to the right of Sixel graphics instead of next line.
    pub sixel_cursor_to_right: bool,
    /// DECSET 9001: Windows Terminal Win32 Input Mode.
    pub win32_input_mode: bool,

    /// Keypad application mode (`DECKPAM` / `DECKPNM`).
    pub application_keypad: bool,
    /// xterm `modifyOtherKeys` resource level (`CSI > 4 ; m`: 0 = off, 1 = other keys, 2 = all).
    pub modify_other_keys: u8,
    /// `DECSACE` (`CSI Ps * x`): `true` = rectangular attribute change extent, `false` = stream.
    pub rect_attr_extent: bool,

    pub mouse_tracking: MouseTrackingMode,
    pub mouse_encoding: MouseEncoding,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            insert_mode: false,
            bidi_implicit_mode: true,
            line_feed_new_line_mode: false,
            application_cursor_keys: false,
            reverse_video: false,
            origin_mode: false,
            auto_wrap: true,
            cursor_blink: true,
            cursor_visible: true,
            reverse_wraparound: false,
            left_right_margin_mode: false,
            sixel_scrolling: true,
            alternate_screen: false,
            focus_events: false,
            alternate_scroll: false,
            sgr_pixel_mouse: false,
            sixel_private_color_registers: true,
            bracketed_paste: false,
            synchronized_output: false,
            grapheme_cluster_mode: true,
            color_scheme_updates: false,
            in_band_resize: false,
            bidi_auto_direction: true,
            bidi_base_direction: BidiDirection::Auto,
            sixel_cursor_to_right: false,
            win32_input_mode: false,
            application_keypad: false,
            modify_other_keys: 0,
            rect_attr_extent: false,
            mouse_tracking: MouseTrackingMode::None,
            mouse_encoding: MouseEncoding::X10,
        }
    }
}
