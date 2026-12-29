#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use rustty::base64;
use rustty::{
    InputEncoder, KeyEvent, KeyEventType, KeyModifiers, KittyKeyboardFlags, MouseButton,
    MouseEncoding, MouseEventKind, MouseTrackingMode, Osc66Params, TerminalKey, TerminalModes,
    UrlDetector, Utf8StreamDecoder, cell_width,
};

#[derive(Arbitrary, Debug)]
enum FuzzKey {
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
    F(u8),
}

impl From<FuzzKey> for TerminalKey {
    fn from(k: FuzzKey) -> Self {
        match k {
            FuzzKey::Char(c) => TerminalKey::Char(c),
            FuzzKey::Enter => TerminalKey::Enter,
            FuzzKey::Tab => TerminalKey::Tab,
            FuzzKey::Backspace => TerminalKey::Backspace,
            FuzzKey::Escape => TerminalKey::Escape,
            FuzzKey::Up => TerminalKey::Up,
            FuzzKey::Down => TerminalKey::Down,
            FuzzKey::Right => TerminalKey::Right,
            FuzzKey::Left => TerminalKey::Left,
            FuzzKey::Home => TerminalKey::Home,
            FuzzKey::End => TerminalKey::End,
            FuzzKey::Insert => TerminalKey::Insert,
            FuzzKey::Delete => TerminalKey::Delete,
            FuzzKey::PageUp => TerminalKey::PageUp,
            FuzzKey::PageDown => TerminalKey::PageDown,
            FuzzKey::F(n) => TerminalKey::F(n),
        }
    }
}

#[derive(Arbitrary, Debug)]
enum FuzzEventType {
    Press,
    Repeat,
    Release,
}

#[derive(Arbitrary, Debug)]
enum FuzzMouseButton {
    Left,
    Middle,
    Right,
    Release,
    WheelUp,
    WheelDown,
}

#[derive(Arbitrary, Debug)]
enum FuzzMouseKind {
    Press,
    Release,
    Move,
}

#[derive(Arbitrary, Debug)]
enum FuzzMouseTracking {
    None,
    X10,
    Normal,
    ButtonEvent,
    AnyEvent,
}

#[derive(Arbitrary, Debug)]
enum FuzzMouseEncoding {
    X10,
    Sgr,
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    raw_bytes: Vec<u8>,
    url_text: String,
    key: FuzzKey,
    key_mods: u8,
    event_type: FuzzEventType,
    key_text: Option<String>,
    kitty_flags: u8,
    modify_other_keys: u8,
    sgr_pixel_mouse: bool,
    app_cursor: bool,
    bracketed_paste: bool,
    focus_events: bool,
    in_band_resize: bool,
    mouse_button: FuzzMouseButton,
    mouse_kind: FuzzMouseKind,
    mouse_tracking: FuzzMouseTracking,
    mouse_encoding: FuzzMouseEncoding,
    mouse_col: usize,
    mouse_row: usize,
    paste_text: String,
    resize_rows: usize,
    resize_cols: usize,
    resize_px_h: usize,
    resize_px_w: usize,
}

fuzz_target!(|input: FuzzInput| {
    let raw = &input.raw_bytes[..input.raw_bytes.len().min(4096)];

    // 1. Base64 decode on arbitrary bytes & round-trip on raw bytes.
    let _ = base64::decode(raw);
    let encoded = base64::encode(raw);
    let roundtrip = base64::decode(encoded.as_bytes()).expect("base64::encode output must decode");
    assert_eq!(roundtrip.as_slice(), raw);

    // 2. Streaming UTF-8 decoder must never panic and every emitted char has width in 0..=2.
    let mut decoder = Utf8StreamDecoder::new();
    for &b in raw {
        if let Some(ch) = decoder.decode(b) {
            let w = cell_width(ch);
            assert!(w <= 2, "cell_width must be in 0..=2, got {w}");
        }
    }

    // 3. URL detector invariants: display-column spans in bounds and non-empty URLs.
    let url_sample: String = input.url_text.chars().take(1024).collect();
    let display_width: usize = url_sample.chars().map(cell_width).sum();
    let urls = UrlDetector::detect_urls(&url_sample, 0);
    for u in urls {
        assert!(!u.url.is_empty());
        assert!(u.start_col <= u.end_col);
        assert!(u.end_col < display_width);
    }

    // 3b. OSC 66 text-sizing metadata parser invariants.
    if let Some(p) = Osc66Params::parse(&url_sample) {
        assert!((1..=7).contains(&p.scale));
        assert!(p.width <= 7);
        assert!(p.v_align <= 2);
        assert!(p.h_align <= 2);
        assert!(p.font_scale() > 0.0);
    }

    // 4. InputEncoder paths (key, mouse, paste, focus, in-band resize).
    let mut modes = TerminalModes::default();
    modes.application_cursor_keys = input.app_cursor;
    modes.bracketed_paste = input.bracketed_paste;
    modes.focus_events = input.focus_events;
    modes.in_band_resize = input.in_band_resize;
    modes.modify_other_keys = input.modify_other_keys % 3;
    modes.sgr_pixel_mouse = input.sgr_pixel_mouse;
    modes.mouse_tracking = match input.mouse_tracking {
        FuzzMouseTracking::None => MouseTrackingMode::None,
        FuzzMouseTracking::X10 => MouseTrackingMode::X10,
        FuzzMouseTracking::Normal => MouseTrackingMode::Normal,
        FuzzMouseTracking::ButtonEvent => MouseTrackingMode::ButtonEvent,
        FuzzMouseTracking::AnyEvent => MouseTrackingMode::AnyEvent,
    };
    modes.mouse_encoding = match input.mouse_encoding {
        FuzzMouseEncoding::X10 => MouseEncoding::X10,
        FuzzMouseEncoding::Sgr => MouseEncoding::Sgr,
    };

    let key_event = KeyEvent {
        key: input.key.into(),
        modifiers: KeyModifiers::from_bits(input.key_mods),
        event_type: match input.event_type {
            FuzzEventType::Press => KeyEventType::Press,
            FuzzEventType::Repeat => KeyEventType::Repeat,
            FuzzEventType::Release => KeyEventType::Release,
        },
        text: input
            .key_text
            .map(|t| t.chars().take(64).collect::<String>()),
        shifted_key: None,
        base_layout_key: None,
    };
    let kitty = KittyKeyboardFlags::from_bits(input.kitty_flags & 0x1F);
    let _ = InputEncoder::encode_key(&key_event, &modes, kitty);
    let scroll_lines = (input.mouse_row as i32).wrapping_sub(128);
    let _ = InputEncoder::encode_alternate_scroll(scroll_lines, &modes);
    let mut alt_scroll_modes = modes.clone();
    alt_scroll_modes.alternate_screen = true;
    alt_scroll_modes.alternate_scroll = true;
    alt_scroll_modes.mouse_tracking = MouseTrackingMode::None;
    let _ = InputEncoder::encode_alternate_scroll(scroll_lines, &alt_scroll_modes);

    let button = match input.mouse_button {
        FuzzMouseButton::Left => MouseButton::Left,
        FuzzMouseButton::Middle => MouseButton::Middle,
        FuzzMouseButton::Right => MouseButton::Right,
        FuzzMouseButton::Release => MouseButton::Release,
        FuzzMouseButton::WheelUp => MouseButton::WheelUp,
        FuzzMouseButton::WheelDown => MouseButton::WheelDown,
    };
    let kind = match input.mouse_kind {
        FuzzMouseKind::Press => MouseEventKind::Press,
        FuzzMouseKind::Release => MouseEventKind::Release,
        FuzzMouseKind::Move => MouseEventKind::Move,
    };
    let _ = InputEncoder::encode_mouse(
        button,
        kind,
        input.mouse_col,
        input.mouse_row,
        KeyModifiers::from_bits(input.key_mods & 0x0F),
        &modes,
    );

    let paste_sample: String = input.paste_text.chars().take(512).collect();
    let encoded_paste = InputEncoder::encode_paste(&paste_sample, &modes);
    if modes.bracketed_paste {
        // Inner payload must not contain an unescaped bracketed-paste end marker.
        assert!(encoded_paste.starts_with(b"\x1b[200~"));
        assert!(encoded_paste.ends_with(b"\x1b[201~"));
        let inner = &encoded_paste[6..encoded_paste.len() - 6];
        assert!(
            !inner.windows(6).any(|w| w == b"\x1b[201~"),
            "bracketed paste inner payload contains unescaped end marker"
        );
    }

    let _ = InputEncoder::encode_focus(true, &modes);
    let _ = InputEncoder::encode_focus(false, &modes);
    let _ = InputEncoder::encode_in_band_resize(
        input.resize_rows,
        input.resize_cols,
        input.resize_px_h,
        input.resize_px_w,
        &modes,
    );
});
