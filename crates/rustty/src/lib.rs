//! **Rustty** — a modern, high-performance, zero-bloat terminal emulator library in pure Rust,
//! modeled on Swiftty and Ghostty (`libghostty-vt`).
//!
//! # Architecture
//! - **Streaming VT500 Parser** ([`VtParser`]): contiguous printable ASCII bulk fast-path,
//!   incremental UTF-8 decoding across split PTY reads, zero-allocation colon-subparameter CSI
//!   parsing (`38:2::R:G:B`, `4:3` curly underlines, Kitty keyboard).
//! - **Packed 12-Byte Cell Grid** ([`Cell`], [`ScreenBuffer`], [`ScrollbackRing`]): interned
//!   [`StyleTable`], [`GraphemeTable`], and [`HyperlinkTable`], O(1) circular scrollback ring with
//!   soft-wrap line reflow on resize.
//! - **Modern Protocols**: 24-bit TrueColor, Kitty Keyboard Protocol (`CSI > / < / = / ? u`) +
//!   [`InputEncoder`], Kitty Graphics Protocol (`ESC _ G ... ESC \`), Mode 2026 Synchronized Output,
//!   Mode 2048 In-Band Resize, OSC 7 CWD, OSC 8 hyperlinks, OSC 52 clipboard, OSC 133 semantic
//!   prompt marks, automatic `zsh`/`bash`/`fish` [`ShellIntegration`], and [`UrlDetector`].
//! - **Cross-Platform PTY & Session**: non-blocking POSIX PTY on Unix, ConPTY on Windows, and
//!   lock-free snapshot delivery via [`TerminalSession`].

pub mod base64;
pub mod bidi;
pub mod cell;
pub mod config;
pub mod event;
mod flags;
pub mod grid;
mod hash;
pub mod input;
pub mod iterm2_graphics;
pub mod kitty_graphics;
pub mod kitty_placeholder;
pub mod modes;
pub mod notification;
pub mod parser;
pub mod pty;
pub mod selection;
pub mod session;
pub mod shell_integration;
#[doc(hidden)]
pub mod simd;
pub mod sixel;
pub mod snapshot;
pub mod style;
pub mod terminal;
pub mod text_sizing;
pub mod unicode_width;
pub mod url_detector;

pub use bidi::{BidiDirection, bidi_mirror_char, reorder_row_visual, row_has_rtl};
pub use cell::{Cell, CellFlags, CowTable, GraphemeTable, Hyperlink, HyperlinkTable};
pub use config::{ClipboardPolicy, ShellCommand, TerminalConfiguration, TerminalTheme};
pub use event::{
    AttentionRequest, ClipboardLocation, PointerShape, ProgressState, RichClipboardRequest,
    ShellEnv, TerminalEvent, TerminalObservation,
};
pub use grid::{
    Charset, CharsetState, CursorShape, CursorState, GridRow, LineSize, PromptKind, PromptMark,
    RowRef, RowRefMut, SavedCursor, ScreenBuffer, ScrollbackRing,
};
pub use input::{
    InputEncoder, KeyEvent, KeyEventType, KeyModifiers, KittyKeyboardFlags, KittyKeyboardStack,
    MouseButton, MouseEventKind, TerminalKey,
};
pub use iterm2_graphics::{Iterm2Dimension, Iterm2FileArgs, Iterm2GraphicsState};
pub use kitty_graphics::{
    GraphicsCommandOutcome, KittyAnimationFrame, KittyAnimationState, KittyGraphicsCommand,
    KittyGraphicsStore, KittyImage, KittyImageFormat, KittyImagePlacement, KittyTransmissionMedium,
    sniff_image_dimensions,
};
pub use kitty_placeholder::{
    DecodedPlaceholderCell, KITTY_DIACRITICS, KITTY_PLACEHOLDER_CHAR, ResolvedPlaceholderRun,
    decode_placeholder_cell, diacritic_to_index, index_to_diacritic, is_placeholder_cell,
};
pub use modes::{MouseEncoding, MouseTrackingMode, TerminalModes};
pub use notification::{
    DesktopNotification, NotificationAction, NotificationOccasion, NotificationStore,
    NotificationUrgency,
};
pub use parser::{CsiParams, VtActionHandler, VtParser};
pub use pty::{PtyCallbacks, PtyError, PtyProcess, PtySize, PtySpawnConfig};
pub use selection::{GridPoint, SelectionMode, Side, TerminalSelection};
pub use session::TerminalSession;
pub use shell_integration::{ShellIntegration, ShellKind};
pub use sixel::{
    DecodedSixel, MAX_SIXEL_HEIGHT, MAX_SIXEL_WIDTH, SIXEL_COLOR_REGISTERS, SixelPalette,
    decode_sixel,
};
pub use snapshot::{ResolvedCell, StyledRun, TerminalSnapshot};
pub use style::{
    CellStyle, ColorPalette, StyleFlags, StyleTable, TerminalColor, TerminalRgb, UnderlineStyle,
};
pub use terminal::{Terminal, TerminalCallbacks, XTERM_RUSTTY_TERMINFO};
pub use text_sizing::{MAX_OSC66_TEXT_BYTES, Osc66Params, ScaledTextRun, ScaledTextTable};
pub use unicode_width::{Utf8StreamDecoder, cell_width, cell_width_with_ambiguous};
pub use url_detector::{DetectedUrl, SearchMatch, UrlDetector};
