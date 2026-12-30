//! Versioned HTTPS + WebSocket wire protocol for the Macros Buffer Multiplexer.
//!
//! Standalone, runtime- and GUI-independent protocol crate suitable for native
//! Rust hosts/clients, CLI tools, WebAssembly, or FFI/UniFFI mobile clients
//! (e.g. iOS Swift via XCFramework or JSON Schema / golden-fixture lockstep).
//!
//! All control messages, snapshots, and structured deltas travel as JSON text
//! frames tagged by `type` and `buf_id`. Bulk binary paths (PTY input bytes,
//! paged Hex bytes, and deflate-compressed large JSON snapshots) travel as
//! binary WebSocket frames prefixed with a 9-byte header:
//! `[tag: u8][buf_id: u64 big-endian][payload...]`.

use std::collections::HashMap;
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

pub mod pair;

pub use byte_ot::{ByteEdit, ClientId, HOST_CLIENT_ID};
pub use pair::{PairUri, format_pair_uri, parse_pair_uri};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Minimum wire protocol version accepted by this build.
pub const PROTOCOL_MIN_VERSION: u32 = 1;

/// Maximum single text/hex edit payload accepted from a client (16 MiB).
pub const MAX_EDIT_BYTES: usize = 16 << 20;

/// Maximum single file upload payload accepted by `POST /v1/uploads` (16 MiB).
pub const MAX_UPLOAD_BYTES: usize = MAX_EDIT_BYTES;

/// Binary frame tag: client -> host raw PTY input bytes for `buf_id`.
pub const BIN_TAG_TERM_INPUT: u8 = 0x01;
/// Binary frame tag: host <-> client raw Hex page or delta bytes for `buf_id`.
pub const BIN_TAG_HEX_BYTES: u8 = 0x02;
/// Binary frame tag: deflate-compressed UTF-8 JSON (`ClientMsg` or `ServerMsg`).
pub const BIN_TAG_DEFLATE_JSON: u8 = 0x03;

/// Size of the binary frame prefix (`tag` + big-endian `buf_id`).
pub const BIN_HEADER_LEN: usize = 9;

/// Payload threshold above which [`encode_server_frame`] may compress JSON with deflate.
pub const COMPRESS_THRESHOLD_BYTES: usize = 32 * 1024;

/// Stable monotonic identifier for a buffer within a single host session.
/// Never reused even if a buffer is renamed or killed.
pub type BufferId = u64;

/// The five first-class buffer kinds supported by the multiplexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferKind {
    Text,
    Special,
    Terminal,
    Grid,
    Hex,
}

impl BufferKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Special => "special",
            Self::Terminal => "term",
            Self::Grid => "grid",
            Self::Hex => "hex",
        }
    }
}

/// Access level granted to an authenticated peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessLevel {
    ReadOnly,
    ReadWrite,
    Owner,
}

/// Capabilities granted to an authenticated peer on `Welcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPermissions {
    pub level: AccessLevel,
    pub can_edit: bool,
    pub can_save: bool,
    pub can_eval_commands: bool,
    pub can_open_files: bool,
}

impl PeerPermissions {
    pub fn for_level(level: AccessLevel) -> Self {
        match level {
            AccessLevel::ReadOnly => Self {
                level,
                can_edit: false,
                can_save: false,
                can_eval_commands: false,
                can_open_files: false,
            },
            AccessLevel::ReadWrite => Self {
                level,
                can_edit: true,
                can_save: true,
                can_eval_commands: false,
                can_open_files: true,
            },
            AccessLevel::Owner => Self {
                level,
                can_edit: true,
                can_save: true,
                can_eval_commands: true,
                can_open_files: true,
            },
        }
    }
}

/// Resize policy for multiplexed terminal buffers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalResizePolicy {
    /// Rex-style: the most recently focused/typing client sets the PTY size.
    #[default]
    Active,
    /// tmux-style: minimum cols x minimum rows across all attached clients.
    Smallest,
    /// Host GUI controls PTY dimensions; remote clients scroll/clip.
    Host,
}

impl TerminalResizePolicy {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "smallest" => Self::Smallest,
            "host" => Self::Host,
            _ => Self::Active,
        }
    }
}

/// Summary metadata for one buffer exposed by a host session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferSummary {
    pub buf_id: BufferId,
    /// Host-side buffer name (unprefixed, e.g. `main.rs`, `*magit*`, `*terminal*`).
    pub name: String,
    pub kind: BufferKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub major_mode: String,
    pub modified: bool,
    pub read_only: bool,
    pub rev: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_mode: Option<String>,
    /// Approximate size (bytes for text/hex, row count for grid, scrollback lines for term).
    pub size_hint: usize,
    /// `true` when a foreground command or agent is actively running in this terminal buffer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub command_running: bool,
    /// `true` when this buffer has an unread completion or alert badge.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_unread: bool,
}

/// Recursive binary split-pane layout tree for a host workspace tab group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WirePaneLayout {
    Leaf {
        pane_id: usize,
        buf_id: BufferId,
    },
    Split {
        /// `true` = stacked top/bottom (`SplitAxis::Vertical`);
        /// `false` = side by side (`SplitAxis::Horizontal`).
        vertical: bool,
        /// Fraction `[0.1, 0.9]` of extent given to child `a`.
        ratio: f32,
        a: Box<WirePaneLayout>,
        b: Box<WirePaneLayout>,
    },
}

impl WirePaneLayout {
    /// In-order `(pane_id, buf_id)` leaves of this split tree.
    pub fn leaves(&self) -> Vec<(usize, BufferId)> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<(usize, BufferId)>) {
        match self {
            Self::Leaf { pane_id, buf_id } => out.push((*pane_id, *buf_id)),
            Self::Split { a, b, .. } => {
                a.collect_leaves(out);
                b.collect_leaves(out);
            }
        }
    }

    /// Number of leaf panes in this layout tree.
    pub fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf { .. } => 1,
            Self::Split { a, b, .. } => a.leaf_count() + b.leaf_count(),
        }
    }

    /// Whether this layout tree contains `pane_id`.
    pub fn contains_pane(&self, pane_id: usize) -> bool {
        match self {
            Self::Leaf { pane_id: id, .. } => *id == pane_id,
            Self::Split { a, b, .. } => a.contains_pane(pane_id) || b.contains_pane(pane_id),
        }
    }

    /// First pane displaying `buf_id`, if present.
    pub fn find_buffer_pane(&self, buf_id: BufferId) -> Option<usize> {
        match self {
            Self::Leaf {
                pane_id,
                buf_id: id,
            } => (*id == buf_id).then_some(*pane_id),
            Self::Split { a, b, .. } => a
                .find_buffer_pane(buf_id)
                .or_else(|| b.find_buffer_pane(buf_id)),
        }
    }
}

/// One workspace tab group on the host, including its split-pane layout tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireTabGroup {
    pub id: u64,
    pub active: bool,
    pub selected_pane: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed_pane: Option<usize>,
    pub layout: WirePaneLayout,
    /// Workspace directory (e.g. from terminal CWD or lead file parent) used to
    /// label multi-pane tab groups consistently with the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Whether this tab group remains visible in the title bar even when none
    /// of its panes display a `Primary` buffer (e.g. an explicitly opened
    /// `*scratch*` or mode-less plugin buffer tab group).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_non_primary: bool,
}

/// Host session summary returned by `GET /v1/session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub protocol: u32,
    pub session_id: String,
    pub host: String,
    pub macros_version: String,
    pub cwd: String,
    pub capabilities: Vec<String>,
    pub buffer_count: usize,
    pub client_count: usize,
    pub peer_user: Option<String>,
    pub peer_node: Option<String>,
    pub permissions: PeerPermissions,
}

/// Text buffer metadata transmitted on attach/resync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMeta {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub major_mode: String,
    #[serde(default)]
    pub minor_modes: Vec<String>,
    pub modified: bool,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrow: Option<(usize, usize)>,
    /// Display-relevant buffer-local vars (`org-active`, `tab-width`, etc.).
    #[serde(default)]
    pub locals: HashMap<String, String>,
}

/// A serialized LSP diagnostic for painting squiggles & gutter dots on a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDiagnostic {
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// 1 = Error, 2 = Warning, 3 = Info, 4 = Hint.
    pub severity: u8,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Inline image reference (actual bytes fetched lazily via `GET /v1/blobs/{sha256}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLineImage {
    pub line: usize,
    pub sha256: String,
    pub width: usize,
}

/// Serde helper for `HashMap<usize, V>` inside internally-tagged enums
/// (`#[serde(tag = "type")]`), where `serde` buffers JSON object keys as
/// strings before delegating to the variant's deserializer.
mod usize_map {
    use serde::de::{Deserializer, MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Serialize, Serializer};
    use std::collections::HashMap;
    use std::fmt;
    use std::marker::PhantomData;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum UsizeKey {
        Int(usize),
        Str(String),
    }

    impl UsizeKey {
        fn into_usize<E: serde::de::Error>(self) -> Result<usize, E> {
            match self {
                Self::Int(n) => Ok(n),
                Self::Str(s) => s.parse::<usize>().map_err(E::custom),
            }
        }
    }

    pub fn serialize<V, S>(map: &HashMap<usize, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        V: Serialize,
        S: Serializer,
    {
        let mut ser = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            ser.serialize_entry(&k.to_string(), v)?;
        }
        ser.end()
    }

    pub fn deserialize<'de, V, D>(deserializer: D) -> Result<HashMap<usize, V>, D::Error>
    where
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct UsizeMapVisitor<V>(PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for UsizeMapVisitor<V> {
            type Value = HashMap<usize, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map with usize (or stringified usize) keys")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut out = HashMap::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((k, v)) = access.next_entry::<UsizeKey, V>()? {
                    out.insert(k.into_usize()?, v);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(UsizeMapVisitor(PhantomData))
    }
}

/// Full overlay, special-buffer decoration, and diagnostic state for a buffer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecorationState {
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub line_faces: HashMap<usize, String>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub line_icons: HashMap<usize, Vec<(usize, String, Option<String>)>>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub gutter_dots: HashMap<usize, String>,
    /// Line index -> diff mark (`"added"` | `"modified"` | `"removed"`).
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub diff_marks: HashMap<usize, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub line_images: Vec<WireLineImage>,
    /// Markdown image sources in a Writer (`prose-mode`) buffer mapped to
    /// content-addressed host blobs (`src -> sha256`), fetched via `/v1/blobs/{sha256}`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub prose_images: HashMap<String, String>,
    /// Overlay face spans `(start_byte, end_byte, face_name)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_faces: Vec<(usize, usize, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_ranges: Vec<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folds: Vec<(usize, usize)>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub suffixes: HashMap<usize, (String, String)>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub indents: HashMap<usize, usize>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub scales: HashMap<usize, f32>,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub fold_markers: HashMap<usize, bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<WireDiagnostic>,
}

/// One syntax-highlighted byte range (`[start, end)`) and its Macros theme face
/// name (e.g. `"keyword"`, `"string"`, `"comment"`, `"function"`, `"type"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireHighlightSpan {
    pub start: usize,
    pub end: usize,
    pub face: String,
}

/// One named Macros theme face's display attributes (for `"theme"`-capable clients).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFaceStyle {
    /// Foreground hex color (`#rrggbb` or `#rrggbbaa`), if set on this face.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<String>,
    /// Background hex color (`#rrggbb` or `#rrggbbaa`), if set on this face.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub wavy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
}

/// Active host theme snapshot streamed to clients advertising the `"theme"`
/// capability (on connect and whenever the host switches themes or updates faces).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireThemePalette {
    /// Active theme name (e.g. `"macros-dark"`, `"macros-light"`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `true` when the theme background is dark (`lightness < 0.5`).
    pub is_dark: bool,
    /// Resolved default editor background (`#rrggbb` or `#rrggbbaa`).
    pub background: String,
    /// Resolved default editor foreground (`#rrggbb` or `#rrggbbaa`).
    pub foreground: String,
    /// All defined Macros faces (syntax faces like `"keyword"`, `"string"`,
    /// `"comment"`, overlay/special faces like `"magit-added"`, and terminal
    /// ANSI colors `"terminal-color-0"`..=`"terminal-color-15"`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub faces: HashMap<String, WireFaceStyle>,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// One discoverable host command or mode-specific action for touch command
/// palettes (`M-x`) and context-aware mobile toolbars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCommandInfo {
    /// Command name invocable via `ClientMsg::EvalCommand` (e.g. `"magit-status"`).
    pub name: String,
    /// Optional documentation string scraped from host docs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// Optional key sequence bound to this command in the target buffer's mode
    /// (e.g. `"s"`, `"c c"`, `"C-x C-s"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Mode name owning `key`, when mode-specific (e.g. `"magit-status"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// One entry inside a structured directory listing (`ServerMsg::DirectoryListing`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDirEntry {
    /// Basename (e.g. `"main.rs"`, `"src"`).
    pub name: String,
    /// Full host path suitable for `ClientMsg::OpenFile` or nested `ListDirectory`.
    pub path: String,
    pub is_dir: bool,
    /// File size in bytes (`0` for directories).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub size: u64,
    /// Optional two-character git porcelain status code (e.g. `" M"`, `"A "`, `"??"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
}

/// One buffer subscription target inside `ClientMsg::BatchSubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchSubscribeItem {
    pub buf_id: BufferId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<ViewportHint>,
}

/// One styled run inside a serialized terminal row (RLE-friendly).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermRun {
    pub text: String,
    /// Packed `0xRRGGBB` foreground (or `None` for default terminal fg or ANSI palette).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<u32>,
    /// Packed `0xRRGGBB` background (or `None` for default terminal bg or ANSI palette).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<u32>,
    /// ANSI palette index `0..=15` for foreground so remote clients render with
    /// their own theme's 16 ANSI colors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg_ansi: Option<u8>,
    /// ANSI palette index `0..=15` for background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_ansi: Option<u8>,
    /// Bitflags: 1=bold, 2=italic, 4=underline, 8=dim, 16=inverse, 32=strikeout.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub flags: u8,
    /// Underline style: 0=none, 1=single, 2=double, 3=curly, 4=dotted, 5=dashed.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub underline_style: u8,
    /// Packed `0xRRGGBB` explicit underline color (SGR 58).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline_color: Option<u32>,
    /// Whether this run carries an OSC 8 hyperlink.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_hyperlink: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermRow {
    pub row: usize,
    pub runs: Vec<WireTermRun>,
}

/// Live terminal input/tracking modes synchronized from host PTY to clients.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermModes {
    #[serde(default, skip_serializing_if = "is_false")]
    pub application_cursor_keys: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub application_keypad: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bracketed_paste: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focus_events: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alternate_screen: bool,
    /// 0=None, 1=X10, 2=Normal, 3=ButtonEvent, 4=AnyEvent.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub mouse_tracking: u8,
    /// 0=X10, 1=SGR (Mode 1006).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub mouse_encoding: u8,
    /// Active Kitty Keyboard Protocol progressive enhancement bitflags.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub kitty_keyboard_flags: u8,
}

impl WireTermModes {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// OSC 133 semantic prompt mark on a terminal row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireTermPromptMark {
    Prompt,
    Success,
    Failure { code: i32 },
}

/// Visible Kitty Graphics image placement inside a terminal viewport.
/// Actual PNG bytes are fetched lazily via `GET /v1/blobs/{sha256}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermImagePlacement {
    pub sha256: String,
    pub row: i32,
    pub col: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub z_index: i32,
}

/// One scrollback search match returned by `ServerMsg::TermSearchResults`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermSearchMatch {
    /// Absolute line index (0 = oldest line in scrollback).
    pub line: usize,
    pub start_col: usize,
    pub length: usize,
}

/// Resolved terminal link target returned by `ServerMsg::TermLinkResolved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireTermLinkTarget {
    Url {
        url: String,
    },
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        col: Option<usize>,
    },
}

/// Complete terminal grid snapshot sent on attach/resync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    /// Cursor shape: 0=Block, 1=Underline, 2=Bar.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub cursor_shape: u8,
    pub title: String,
    pub exited: bool,
    pub lines: Vec<WireTermRow>,
    #[serde(default, skip_serializing_if = "WireTermModes::is_default")]
    pub modes: WireTermModes,
    /// Live working directory tracked via OSC 7 (or initial launch directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Total scrollback lines available above the live viewport.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub scrollback_count: usize,
    /// Sparse `(row, mark)` OSC 133 semantic prompt marks on visible rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_marks: Vec<(usize, WireTermPromptMark)>,
    /// Visible Kitty Graphics image placements (bytes fetched via `/v1/blobs/{sha256}`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<WireTermImagePlacement>,
}

/// Incremental terminal update (only dirty rows + cursor/title/exit changes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTermDelta {
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    /// Cursor shape: 0=Block, 1=Underline, 2=Bar.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub cursor_shape: u8,
    pub dirty_rows: Vec<WireTermRow>,
    #[serde(default, skip_serializing_if = "WireTermModes::is_default")]
    pub modes: WireTermModes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub scrollback_count: usize,
    /// Updated OSC 133 prompt marks when changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_marks: Option<Vec<(usize, WireTermPromptMark)>>,
    /// Updated Kitty Graphics image placements when changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<WireTermImagePlacement>>,
}

/// Viewport hint sent by a client when subscribing/scrolling a Grid or Hex buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewportHint {
    Grid {
        sheet: usize,
        row_start: usize,
        row_end: usize,
        col_start: usize,
        col_end: usize,
    },
    Hex {
        byte_offset: usize,
        byte_len: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GridSheetMeta {
    pub name: String,
    pub rows: usize,
    pub cols: usize,
    pub frozen_rows: usize,
    pub frozen_cols: usize,
    #[serde(default, with = "usize_map", skip_serializing_if = "HashMap::is_empty")]
    pub col_widths: HashMap<usize, f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GridMeta {
    pub active_sheet: usize,
    pub sheets: Vec<GridSheetMeta>,
    pub modified: bool,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGridCell {
    pub row: usize,
    pub col: usize,
    /// Displayed formatted text (recalculated formula result or literal).
    pub display: String,
    /// Raw editable input (e.g. `=SUM(A1:A10)`), omitted when identical to `display`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Optional style summary (bold, fg/bg hex, number format, wrap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<WireCellStyle>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCellStyle {
    #[serde(default)]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_fmt: Option<String>,
    #[serde(default)]
    pub wrap: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridViewportData {
    pub sheet: usize,
    pub row_start: usize,
    pub row_end: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub cells: Vec<WireGridCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GridMutation {
    SetCell {
        sheet: usize,
        row: usize,
        col: usize,
        input: String,
    },
    ClearRange {
        sheet: usize,
        row_start: usize,
        col_start: usize,
        row_end: usize,
        col_end: usize,
    },
    InsertRows {
        sheet: usize,
        at: usize,
        count: usize,
    },
    DeleteRows {
        sheet: usize,
        at: usize,
        count: usize,
    },
    InsertCols {
        sheet: usize,
        at: usize,
        count: usize,
    },
    DeleteCols {
        sheet: usize,
        at: usize,
        count: usize,
    },
    SortCol {
        sheet: usize,
        col: usize,
        ascending: bool,
    },
    SetCellStyle {
        sheet: usize,
        row: usize,
        col: usize,
        style: WireCellStyle,
    },
    AddSheet {
        name: String,
    },
    DeleteSheet {
        sheet: usize,
    },
    RenameSheet {
        sheet: usize,
        name: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GridAppliedDelta {
    pub sheet: usize,
    /// Changed cells (including recalculated formula dependents).
    pub cells: Vec<WireGridCell>,
    /// Updated workbook metadata when sheet count/extents/names changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<GridMeta>,
    /// If true, clients should re-request their current viewport (e.g. after sort/row delete).
    #[serde(default)]
    pub invalidate_viewport: bool,
}

/// Byte-level mutation on a Hex buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HexMutation {
    Overwrite { offset: usize, bytes_b64: String },
    Insert { offset: usize, bytes_b64: String },
    Delete { offset: usize, len: usize },
}

/// Validated, decoded byte-level hex mutation ready to apply to a byte buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedHexMutation {
    Overwrite { offset: usize, bytes: Vec<u8> },
    Insert { offset: usize, bytes: Vec<u8> },
    Delete { offset: usize, len: usize },
}

impl HexMutation {
    /// Decode base64 bytes and validate that payloads stay within `max_bytes`.
    pub fn decode_checked(
        &self,
        max_bytes: usize,
    ) -> Result<DecodedHexMutation, (ErrorCode, String)> {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as B64;

        match self {
            Self::Overwrite { offset, bytes_b64 } => {
                let bytes = B64.decode(bytes_b64).map_err(|e| {
                    (
                        ErrorCode::InvalidRequest,
                        format!("invalid hex base64: {e}"),
                    )
                })?;
                if bytes.len() > max_bytes {
                    return Err((
                        ErrorCode::PayloadTooLarge,
                        format!("hex edit exceeds {max_bytes} bytes"),
                    ));
                }
                Ok(DecodedHexMutation::Overwrite {
                    offset: *offset,
                    bytes,
                })
            }
            Self::Insert { offset, bytes_b64 } => {
                let bytes = B64.decode(bytes_b64).map_err(|e| {
                    (
                        ErrorCode::InvalidRequest,
                        format!("invalid hex base64: {e}"),
                    )
                })?;
                if bytes.len() > max_bytes {
                    return Err((
                        ErrorCode::PayloadTooLarge,
                        format!("hex insert exceeds {max_bytes} bytes"),
                    ));
                }
                Ok(DecodedHexMutation::Insert {
                    offset: *offset,
                    bytes,
                })
            }
            Self::Delete { offset, len } => Ok(DecodedHexMutation::Delete {
                offset: *offset,
                len: *len,
            }),
        }
    }
}

impl DecodedHexMutation {
    /// Apply this validated mutation in-place to a raw `Vec<u8>` buffer.
    pub fn apply_to_vec(&self, buf: &mut Vec<u8>) {
        match self {
            Self::Overwrite { offset, bytes } => {
                let start = (*offset).min(buf.len());
                let end = start.saturating_add(bytes.len());
                if end > buf.len() {
                    buf.resize(end, 0);
                }
                buf[start..end].copy_from_slice(bytes);
            }
            Self::Insert { offset, bytes } => {
                let pos = (*offset).min(buf.len());
                buf.splice(pos..pos, bytes.iter().copied());
            }
            Self::Delete { offset, len } => {
                let start = (*offset).min(buf.len());
                let end = start.saturating_add(*len).min(buf.len());
                buf.drain(start..end);
            }
        }
    }
}

/// Domain action dispatched from a remote special buffer to the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpecialInput {
    /// Named Scheme or editor command (e.g. `magit-stage`, `magit-toggle-fold`).
    Command { name: String },
    /// Raw chord string (e.g. `"tab"`, `"enter"`, `"s"`).
    Key { chord: String },
}

/// LSP request kinds routed from a remote client to the host's language servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteLspKind {
    Hover,
    Complete,
    Definition,
    References,
    CodeAction,
    Rename { new_name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLspLocation {
    pub path: String,
    pub line: usize,
    pub col: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buf_id: Option<BufferId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCompletionItem {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteLspResult {
    Hover { text: Option<String> },
    Completions { items: Vec<WireCompletionItem> },
    Locations { locations: Vec<WireLspLocation> },
    Actions { titles: Vec<String> },
    Renamed { files_changed: usize },
    Error { message: String },
}

/// Interactive prompt forwarded from a remote `SpecialAction` back to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Minibuffer,
    Confirm,
    Choice,
}

/// One selectable row in a remote transient popup menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTransientRow {
    /// Raw key/chord string for keyboard dispatch (e.g. `"c"`, `"shift-p"`, `"n"`).
    pub key: String,
    /// Human-friendly key label (e.g. `"P"`, `"C-c"`), omitted when identical to `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_display: Option<String>,
    /// Human-readable display label (e.g. `"Commit"`, `"[x] Amend HEAD"`).
    pub label: String,
    /// Scheme command name dispatched when this row is activated.
    pub command: String,
    /// Switch state (`Some(true)` for `[x] ` / `[*] `, `Some(false)` for `[ ] `),
    /// enabling touch/mobile clients to render native toggle rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_state: Option<bool>,
}

/// One titled or untitled column of rows in a remote transient popup menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTransientColumn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub rows: Vec<WireTransientRow>,
}

/// Detect Macros's transient switch prefix (`"[x] "`, `"[*] "`, or `"[ ] "`).
pub fn parse_transient_switch(label: &str) -> Option<bool> {
    if label.starts_with("[x] ") || label.starts_with("[*] ") {
        Some(true)
    } else if label.starts_with("[ ] ") {
        Some(false)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub col: usize,
    pub text: String,
}

/// Cursor / selection state for remote presence indicators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorState {
    /// Byte offset (text/special), byte offset (hex), or `(row << 32) | col` (grid).
    pub point: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePeerCursor {
    pub client_id: ClientId,
    pub label: String,
    /// Accent color index (0..7) assigned deterministically per client.
    pub color_slot: u8,
    pub cursor: CursorState,
}

/// Structured protocol error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ProtocolMismatch,
    Unauthorized,
    Forbidden,
    BufferNotFound,
    ResyncRequired,
    ReadOnlyOrNarrowed,
    PayloadTooLarge,
    TooManyInflight,
    SlowConsumer,
    InvalidRequest,
    Internal,
}

/// `POST /v1/pair/exchange` request body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairExchangeRequest {
    pub code: String,
    pub client_name: String,
}

/// `POST /v1/pair/exchange` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairExchangeResponse {
    pub host_name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_fingerprint: Option<String>,
    /// Issued bearer token for `LocalHttps` or token-authenticated sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub permissions: PeerPermissions,
}

/// `POST /v1/uploads` response body describing a file stored on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadResponse {
    /// Absolute path where the uploaded file was stored on the host.
    pub path: String,
    /// Number of bytes written to disk.
    pub size: usize,
    /// Lowercase hex SHA-256 digest of the uploaded bytes.
    pub sha256: String,
    /// Markdown image destination to insert into a Writer buffer (relative path
    /// like `assets/shot.png` when the buffer is saved, or the staged host path
    /// when unsaved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_src: Option<String>,
    /// `true` when stored in the host's temporary upload staging directory
    /// (to be relocated beside the document on first save).
    #[serde(default, skip_serializing_if = "is_false")]
    pub staged: bool,
}

/// Messages sent from a client to the multiplexer host over `/v1/multiplexer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        protocol_min: u32,
        protocol_max: u32,
        client_name: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    ListBuffers,
    Subscribe {
        buf_id: BufferId,
        #[serde(default)]
        last_seen_rev: Option<u64>,
        #[serde(default)]
        viewport: Option<ViewportHint>,
    },
    /// Subscribe to multiple buffers in a single round-trip (e.g. resuming a
    /// dual-pane mobile layout).
    BatchSubscribe {
        buffers: Vec<BatchSubscribeItem>,
    },
    Unsubscribe {
        buf_id: BufferId,
    },
    /// Inform the host that the client is entering background: pause non-essential
    /// live broadcasts (preventing `SlowConsumer` disconnects) and release
    /// terminal resize ownership back to the host or other active clients.
    Suspend,
    /// Inform the host that the client returned to the foreground: resume live
    /// broadcasts and immediately send fresh snapshots for all subscribed buffers.
    Resume,
    UpdateViewport {
        buf_id: BufferId,
        viewport: ViewportHint,
    },
    TextEdit {
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        edits: Vec<ByteEdit>,
    },
    TextUndo {
        buf_id: BufferId,
        redo: bool,
    },
    SpecialAction {
        buf_id: BufferId,
        action: SpecialInput,
        point: usize,
    },
    PromptResponse {
        prompt_id: u64,
        answer: Option<String>,
    },
    /// Invoke a row inside an open remote transient menu.
    TransientInvoke {
        transient_id: u64,
        buf_id: BufferId,
        command: String,
        point: usize,
    },
    /// Dismiss an open remote transient menu without running a command.
    TransientDismiss {
        transient_id: u64,
    },
    TermResize {
        buf_id: BufferId,
        cols: u16,
        rows: u16,
    },
    /// Paste text into a remote terminal respecting the host PTY's live
    /// bracketed-paste mode (Mode 2004).
    TermPaste {
        buf_id: BufferId,
        text: String,
    },
    /// Forward a pointer press/release/move/wheel event into a remote terminal
    /// when mouse tracking is active on the host PTY.
    /// `button`: 0=Left, 1=Middle, 2=Right, 3=WheelUp, 4=WheelDown, 5=None.
    /// `kind`: 0=Press, 1=Release, 2=Move.
    /// `modifiers`: bitmask (1=Shift, 2=Alt, 4=Ctrl, 8=Super).
    TermMouse {
        buf_id: BufferId,
        button: u8,
        kind: u8,
        col: usize,
        row: usize,
        #[serde(default)]
        modifiers: u8,
    },
    /// Forward focus in/out (`CSI I` / `CSI O`) to a remote terminal when Mode
    /// 1004 focus events are enabled on the host PTY.
    TermFocus {
        buf_id: BufferId,
        focused: bool,
    },
    /// Request a per-client scrollback viewport at `display_offset` lines above
    /// live bottom without disturbing the host's own scroll position.
    TermScroll {
        buf_id: BufferId,
        req_id: u64,
        display_offset: usize,
    },
    /// Search a remote terminal's full scrollback + live screen.
    TermSearch {
        buf_id: BufferId,
        req_id: u64,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    /// OSC 133 semantic prompt navigation (`direction`: -1=prev, 1=next,
    /// 0=copy last command output).
    TermPromptNav {
        buf_id: BufferId,
        req_id: u64,
        direction: i8,
        #[serde(default)]
        current_display_offset: usize,
    },
    /// Resolve an OSC 8 hyperlink, plain URL, or host-side `file[:line[:col]]`
    /// path at viewport `(row, col)` and `display_offset`.
    TermResolveLink {
        buf_id: BufferId,
        req_id: u64,
        row: usize,
        col: usize,
        #[serde(default)]
        display_offset: usize,
    },
    /// Spawn a new terminal buffer on the host (without hijacking host focus).
    SpawnTerminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
    },
    GridOp {
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        op: GridMutation,
    },
    HexEdit {
        buf_id: BufferId,
        base_rev: u64,
        client_op_id: u64,
        op: HexMutation,
    },
    LspRequest {
        req_id: u64,
        buf_id: BufferId,
        point: usize,
        kind: RemoteLspKind,
    },
    CompletePath {
        req_id: u64,
        prefix: String,
    },
    /// Structured directory listing (respecting host exclude patterns and
    /// `can_open_files` permissions), defaulting to host `cwd` when `path` is `None`.
    ListDirectory {
        req_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Discover host commands, docstrings, and mode-specific keybindings for
    /// native mobile command palettes (`M-x`) and contextual toolbars.
    ListCommands {
        req_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buf_id: Option<BufferId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    SearchProject {
        req_id: u64,
        query: String,
        #[serde(default)]
        root: Option<String>,
    },
    Presence {
        buf_id: BufferId,
        cursor: CursorState,
    },
    SaveBuffer {
        buf_id: BufferId,
    },
    /// Save `buf_id` under `path` on the host (Emacs `write-file` / `C-x C-w`),
    /// relocating any staged Writer images beside the new file path.
    SaveBufferAs {
        buf_id: BufferId,
        path: String,
    },
    OpenFile {
        path: String,
    },
    /// Open (or refresh) Magit status on the host for the git repository
    /// enclosing `directory` (without disturbing the host user's focus).
    OpenMagit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
    },
    KillBuffer {
        buf_id: BufferId,
    },
    RenameBuffer {
        buf_id: BufferId,
        name: String,
    },
    /// Synchronize a buffer's scroll position from client to host.
    BufferScroll {
        buf_id: BufferId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_group_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<usize>,
        /// Top visible line/row (fractional lines for text/special, top row for
        /// hex, or vertical scroll pixels for grid).
        top_line: f32,
        /// Optional horizontal scroll offset in pixels (text/grid).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        h_scroll: Option<f32>,
    },
    /// Split a pane inside a host workspace tab group.
    SplitPane {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_group_id: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buf_id: Option<BufferId>,
        /// `true` = stacked top/bottom (`SplitAxis::Vertical`);
        /// `false` = side by side (`SplitAxis::Horizontal`).
        vertical: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<f32>,
        /// What to place in the newly created split pane: `"same"` / `"clone"`,
        /// `"new"` / `"empty"`, `"term"` / `"terminal"`, `"scratch"`, or
        /// `None` / `"default"` (use host's split action).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<String>,
    },
    /// Close a split pane inside a host workspace tab group.
    ClosePane {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_group_id: Option<u64>,
        pane_id: usize,
    },
    /// Create a new workspace tab group on the host (e.g. from the client's
    /// title-bar `+` button or `+` hold-click new-buffer menu).
    NewTabGroup {
        /// Initial buffer action: `"terminal"`, `"empty"`, `"grid"`,
        /// `"scratch"`, `"welcome"`, `"program"`, `"command"`, or `None`
        /// (honor host's `startup-buffer` setting).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arg: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
    },
    /// Close an entire workspace tab group on the host (removing the tab group
    /// and killing buffers exclusive to it).
    CloseTabGroup {
        tab_group_id: u64,
    },
    EvalCommand {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        /// Optional remote buffer ID the client is currently viewing so
        /// `(current-buffer)` / `(project-directory)` resolve on the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buf_id: Option<BufferId>,
        /// Optional remote tab group ID so commands opening panes (such as
        /// `compile`) split inside that tab group on the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_group_id: Option<u64>,
    },
    /// Request syntax highlight spans for a specific byte range of a subscribed
    /// text buffer (useful for large files beyond the host's automatic
    /// full-buffer streaming threshold).
    RequestHighlights {
        buf_id: BufferId,
        /// Inclusive start byte offset (clamped to buffer length and UTF-8 boundary).
        start_byte: usize,
        /// Exclusive end byte offset (clamped to buffer length and UTF-8 boundary).
        end_byte: usize,
    },
    Ping {
        seq: u64,
    },
}

/// Category of an actionable terminal notification delivered over the
/// multiplexer protocol. Passive status updates (`command_running`,
/// `has_unread`) travel on [`ServerMsg::BufferUpdated`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireTermNotificationKind {
    /// Explicit terminal desktop notification (`OSC 99`, `OSC 777`, or `OSC 9`).
    Desktop,
    /// A long-running shell command or bound process finished (`>= min_secs`).
    CommandFinished,
    /// An AI coding agent explicitly signaled completion or needs user input.
    AgentFinished,
    /// An actionable terminal bell (e.g. an AI agent approval chime).
    Bell,
}

/// Messages sent from the multiplexer host to a client over `/v1/multiplexer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        protocol: u32,
        capabilities: Vec<String>,
        session_id: String,
        host: String,
        #[serde(default)]
        cwd: String,
        client_id: ClientId,
        policy: PeerPermissions,
    },
    HostShuttingDown {
        reason: String,
    },
    BufferList {
        buffers: Vec<BufferSummary>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tab_groups: Vec<WireTabGroup>,
    },
    /// Broadcast to `"tab_groups"`-capable clients whenever the host's
    /// workspace tab groups or split-pane layouts change.
    TabGroupsUpdated {
        tab_groups: Vec<WireTabGroup>,
    },
    BufferAdded {
        summary: BufferSummary,
    },
    BufferUpdated {
        summary: BufferSummary,
    },
    BufferRemoved {
        buf_id: BufferId,
    },
    TextSnapshot {
        buf_id: BufferId,
        rev: u64,
        text: String,
        meta: Box<TextMeta>,
        decorations: Box<DecorationState>,
    },
    TermSnapshot {
        buf_id: BufferId,
        rev: u64,
        snapshot: WireTermSnapshot,
    },
    GridSnapshot {
        buf_id: BufferId,
        rev: u64,
        meta: GridMeta,
        window: GridViewportData,
    },
    HexSnapshot {
        buf_id: BufferId,
        rev: u64,
        byte_len: usize,
        page_offset: usize,
        bytes_b64: String,
    },
    TextDelta {
        buf_id: BufferId,
        rev: u64,
        origin_client: ClientId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ack_client_op: Option<u64>,
        edits: Vec<ByteEdit>,
    },
    DecorationsDelta {
        buf_id: BufferId,
        rev: u64,
        decorations: Box<DecorationState>,
    },
    /// Tree-sitter syntax highlight spans for a byte range of a text buffer.
    /// Sent only to clients that advertised `"syntax_highlights"` in `Hello`
    /// (or in response to `ClientMsg::RequestHighlights`).
    SyntaxHighlights {
        buf_id: BufferId,
        rev: u64,
        /// Inclusive start byte offset covered by `spans`.
        range_start: usize,
        /// Exclusive end byte offset covered by `spans`.
        range_end: usize,
        /// Non-overlapping styled byte ranges within `[range_start, range_end)`.
        /// Unstyled gaps use the default `"foreground"` face.
        spans: Vec<WireHighlightSpan>,
        /// Resolved language identifier (e.g. `"rust"`, `"python"`, `"scheme"`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// Active host theme palette. Sent on connect and on live theme changes only
    /// to clients that advertised the `"theme"` capability in `Hello`.
    ThemePalette {
        theme: Box<WireThemePalette>,
    },
    TermOutput {
        buf_id: BufferId,
        rev: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        exited: bool,
        delta: WireTermDelta,
    },
    /// Host PTY emitted an OSC 52 clipboard write; clients apply it according
    /// to their local `terminal-clipboard-policy`.
    TermClipboard {
        buf_id: BufferId,
        selection: String,
        text: String,
    },
    /// Actionable terminal notification (explicit `OSC 9`/`777`/`99` desktop
    /// notification, long-running command completion, or AI agent completion /
    /// approval bell). Sent to active clients that advertised
    /// `"term_notifications"` in `Hello`. Passive status changes
    /// (`command_running`, `has_unread`) travel on `BufferUpdated` instead.
    TermNotification {
        buf_id: BufferId,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "is_false")]
        bell: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        command_running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<WireTermNotificationKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notif_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        urgency: Option<u8>,
    },
    /// Response to `ClientMsg::TermScroll` with rows at the requested offset.
    TermScrollbackPage {
        buf_id: BufferId,
        req_id: u64,
        display_offset: usize,
        scrollback_count: usize,
        lines: Vec<WireTermRow>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prompt_marks: Vec<(usize, WireTermPromptMark)>,
    },
    /// Response to `ClientMsg::TermSearch`.
    TermSearchResults {
        buf_id: BufferId,
        req_id: u64,
        scrollback_count: usize,
        matches: Vec<WireTermSearchMatch>,
    },
    /// Response to `ClientMsg::TermPromptNav`.
    TermPromptNavResult {
        buf_id: BufferId,
        req_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_offset: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Response to `ClientMsg::TermResolveLink`.
    TermLinkResolved {
        buf_id: BufferId,
        req_id: u64,
        row: usize,
        start_col: usize,
        end_col: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<WireTermLinkTarget>,
    },
    GridDelta {
        buf_id: BufferId,
        rev: u64,
        origin_client: ClientId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ack_client_op: Option<u64>,
        delta: GridAppliedDelta,
    },
    HexDelta {
        buf_id: BufferId,
        rev: u64,
        origin_client: ClientId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ack_client_op: Option<u64>,
        op: HexMutation,
        new_len: usize,
    },
    LspResponse {
        req_id: u64,
        result: RemoteLspResult,
    },
    PathCompletions {
        req_id: u64,
        entries: Vec<String>,
    },
    /// Response to `ClientMsg::ListDirectory`.
    DirectoryListing {
        req_id: u64,
        path: String,
        entries: Vec<WireDirEntry>,
    },
    /// Response to `ClientMsg::ListCommands`.
    CommandList {
        req_id: u64,
        commands: Vec<WireCommandInfo>,
    },
    SearchResults {
        req_id: u64,
        matches: Vec<SearchHit>,
    },
    PromptRequest {
        prompt_id: u64,
        buf_id: BufferId,
        kind: PromptKind,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial: Option<String>,
        #[serde(default)]
        candidates: Vec<String>,
    },
    /// Status/echo message produced by a remote `EvalCommand`.
    Echo {
        message: String,
    },
    /// Open or refresh a remote transient popup menu for the requesting client.
    TransientOpen {
        transient_id: u64,
        buf_id: BufferId,
        title: String,
        #[serde(default)]
        sticky: bool,
        columns: Vec<WireTransientColumn>,
    },
    /// Close an open remote transient popup menu on the client.
    TransientClose {
        transient_id: u64,
    },
    PresenceUpdate {
        buf_id: BufferId,
        peers: Vec<RemotePeerCursor>,
    },
    Error {
        code: ErrorCode,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_op_id: Option<u64>,
    },
    Pong {
        seq: u64,
    },
}

/// Transport-agnostic WebSocket frame produced by [`encode_server_frame`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodedWsFrame {
    Text(String),
    Binary(Vec<u8>),
}

/// Encode a binary WebSocket frame: `[tag: u8][buf_id: u64 BE][payload...]`.
pub fn encode_binary_frame(tag: u8, buf_id: BufferId, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(BIN_HEADER_LEN + payload.len());
    out.push(tag);
    out.extend_from_slice(&buf_id.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decode a binary WebSocket frame into `(tag, buf_id, payload)`.
pub fn decode_binary_frame(data: &[u8]) -> Result<(u8, BufferId, &[u8]), String> {
    if data.len() < BIN_HEADER_LEN {
        return Err(format!("binary frame too short ({} bytes)", data.len()));
    }
    let tag = data[0];
    let mut id_bytes = [0u8; 8];
    id_bytes.copy_from_slice(&data[1..9]);
    let buf_id = u64::from_be_bytes(id_bytes);
    Ok((tag, buf_id, &data[BIN_HEADER_LEN..]))
}

/// Encode a [`ServerMsg`] into either a plain JSON text frame or (when
/// `allow_deflate` is set and serialized JSON exceeds [`COMPRESS_THRESHOLD_BYTES`])
/// a [`BIN_TAG_DEFLATE_JSON`] binary frame.
pub fn encode_server_frame(msg: &ServerMsg, allow_deflate: bool) -> Result<EncodedWsFrame, String> {
    let json = serde_json::to_string(msg).map_err(|e| format!("serialize ServerMsg: {e}"))?;
    if allow_deflate && json.len() >= COMPRESS_THRESHOLD_BYTES {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(json.as_bytes())
            .map_err(|e| format!("deflate write: {e}"))?;
        let compressed = enc.finish().map_err(|e| format!("deflate finish: {e}"))?;
        if compressed.len() + BIN_HEADER_LEN < json.len() {
            return Ok(EncodedWsFrame::Binary(encode_binary_frame(
                BIN_TAG_DEFLATE_JSON,
                0,
                &compressed,
            )));
        }
    }
    Ok(EncodedWsFrame::Text(json))
}

/// Decode a [`BIN_TAG_DEFLATE_JSON`] payload back to UTF-8 JSON, bounded to `max_bytes`.
pub fn inflate_json_payload(compressed: &[u8], max_bytes: usize) -> Result<String, String> {
    let mut dec = DeflateDecoder::new(compressed).take(max_bytes.saturating_add(1) as u64);
    let mut buf = Vec::new();
    dec.read_to_end(&mut buf)
        .map_err(|e| format!("inflate json: {e}"))?;
    if buf.len() > max_bytes {
        return Err("inflated payload exceeds limit".to_string());
    }
    String::from_utf8(buf).map_err(|e| format!("inflated payload not utf-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_and_server_messages_round_trip() {
        let client_msg = ClientMsg::TextEdit {
            buf_id: 42,
            base_rev: 7,
            client_op_id: 99,
            edits: vec![ByteEdit::new(10, 14, "hello\r\nworld")],
        };
        let encoded = serde_json::to_string(&client_msg).unwrap();
        let decoded: ClientMsg = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, client_msg);

        let server_msg = ServerMsg::GridDelta {
            buf_id: 3,
            rev: 12,
            origin_client: 2,
            ack_client_op: Some(5),
            delta: GridAppliedDelta {
                sheet: 0,
                cells: vec![WireGridCell {
                    row: 1,
                    col: 2,
                    display: "42".into(),
                    raw: Some("=21*2".into()),
                    style: Some(WireCellStyle {
                        bold: true,
                        fg: Some(0x00ff00),
                        ..Default::default()
                    }),
                }],
                meta: None,
                invalidate_viewport: false,
            },
        };
        let s_enc = serde_json::to_string(&server_msg).unwrap();
        let s_dec: ServerMsg = serde_json::from_str(&s_enc).unwrap();
        assert_eq!(s_dec, server_msg);
    }

    #[test]
    fn binary_framing_and_deflate_compression_round_trip() {
        let frame = encode_binary_frame(BIN_TAG_TERM_INPUT, 123456, b"ls -la\r");
        let (tag, id, payload) = decode_binary_frame(&frame).unwrap();
        assert_eq!(tag, BIN_TAG_TERM_INPUT);
        assert_eq!(id, 123456);
        assert_eq!(payload, b"ls -la\r");
        assert!(decode_binary_frame(&[1, 2, 3]).is_err());

        let huge = "the quick brown fox jumps over the lazy dog\n".repeat(2000);
        let snap = ServerMsg::TextSnapshot {
            buf_id: 1,
            rev: 1,
            text: huge.clone(),
            meta: Box::default(),
            decorations: Box::default(),
        };
        let ws = encode_server_frame(&snap, true).unwrap();
        let EncodedWsFrame::Binary(bytes) = ws else {
            panic!("expected deflate-compressed binary frame for large snapshot");
        };
        let (tag, _, compressed) = decode_binary_frame(&bytes).unwrap();
        assert_eq!(tag, BIN_TAG_DEFLATE_JSON);
        let inflated = inflate_json_payload(compressed, 4 << 20).unwrap();
        let parsed: ServerMsg = serde_json::from_str(&inflated).unwrap();
        assert_eq!(parsed, snap);
    }

    /// Golden JSON wire-contract tests to keep external (e.g. Swift Codable) clients in lockstep.
    #[test]
    fn golden_wire_json_tags_and_defaults() {
        let hello: ClientMsg = serde_json::from_str(
            r#"{"type":"hello","protocol_min":1,"protocol_max":1,"client_name":"ios"}"#,
        )
        .unwrap();
        assert_eq!(
            hello,
            ClientMsg::Hello {
                protocol_min: 1,
                protocol_max: 1,
                client_name: "ios".into(),
                capabilities: vec![],
            }
        );

        let welcome_json = serde_json::to_value(ServerMsg::Welcome {
            protocol: 1,
            capabilities: vec!["text".into(), "deflate".into()],
            session_id: "s1".into(),
            host: "workstation".into(),
            cwd: "/home/dev".into(),
            client_id: 2,
            policy: PeerPermissions::for_level(AccessLevel::Owner),
        })
        .unwrap();
        assert_eq!(welcome_json["type"], "welcome");
        assert_eq!(welcome_json["cwd"], "/home/dev");
        assert_eq!(welcome_json["policy"]["level"], "owner");

        // Older hosts omitting `cwd` still deserialize cleanly.
        let legacy_welcome: ServerMsg = serde_json::from_str(
            r#"{"type":"welcome","protocol":1,"capabilities":[],"session_id":"s1","host":"h","client_id":1,"policy":{"level":"read_only","can_edit":false,"can_save":false,"can_eval_commands":false,"can_open_files":false}}"#,
        )
        .unwrap();
        assert!(matches!(legacy_welcome, ServerMsg::Welcome { cwd, .. } if cwd.is_empty()));

        // Transient switch prefix helper.
        assert_eq!(parse_transient_switch("[x] Amend HEAD"), Some(true));
        assert_eq!(parse_transient_switch("[*] --force"), Some(true));
        assert_eq!(parse_transient_switch("[ ] Sign off (-s)"), Some(false));
        assert_eq!(parse_transient_switch("Commit"), None);

        // Golden JSON for TransientOpen / TransientClose / TransientInvoke / TransientDismiss.
        let open_msg = ServerMsg::TransientOpen {
            transient_id: 7,
            buf_id: 5,
            title: "Commit".into(),
            sticky: false,
            columns: vec![
                WireTransientColumn {
                    title: Some("Switches".into()),
                    rows: vec![WireTransientRow {
                        key: "a".into(),
                        key_display: None,
                        label: "[x] Amend HEAD".into(),
                        command: "magit-commit-toggle-amend".into(),
                        switch_state: Some(true),
                    }],
                },
                WireTransientColumn {
                    title: Some("Actions".into()),
                    rows: vec![WireTransientRow {
                        key: "shift-p".into(),
                        key_display: Some("P".into()),
                        label: "Push".into(),
                        command: "magit-push-popup".into(),
                        switch_state: None,
                    }],
                },
            ],
        };
        let open_json = serde_json::to_value(&open_msg).unwrap();
        assert_eq!(open_json["type"], "transient_open");
        assert_eq!(open_json["transient_id"], 7);
        assert_eq!(open_json["buf_id"], 5);
        assert_eq!(open_json["sticky"], false);
        assert_eq!(open_json["columns"][0]["title"], "Switches");
        assert_eq!(open_json["columns"][0]["rows"][0]["switch_state"], true);
        assert!(
            open_json["columns"][0]["rows"][0]
                .get("key_display")
                .is_none()
        );
        assert_eq!(open_json["columns"][1]["rows"][0]["key_display"], "P");
        assert!(
            open_json["columns"][1]["rows"][0]
                .get("switch_state")
                .is_none()
        );
        let decoded_open: ServerMsg = serde_json::from_value(open_json).unwrap();
        assert_eq!(decoded_open, open_msg);

        let close_msg = ServerMsg::TransientClose { transient_id: 7 };
        let close_json = serde_json::to_value(&close_msg).unwrap();
        assert_eq!(close_json["type"], "transient_close");
        assert_eq!(close_json["transient_id"], 7);
        assert_eq!(
            serde_json::from_value::<ServerMsg>(close_json).unwrap(),
            close_msg
        );

        let invoke: ClientMsg = serde_json::from_str(
            r#"{"type":"transient_invoke","transient_id":7,"buf_id":5,"command":"magit-do-commit","point":42}"#,
        )
        .unwrap();
        assert_eq!(
            invoke,
            ClientMsg::TransientInvoke {
                transient_id: 7,
                buf_id: 5,
                command: "magit-do-commit".into(),
                point: 42,
            }
        );

        let dismiss: ClientMsg =
            serde_json::from_str(r#"{"type":"transient_dismiss","transient_id":7}"#).unwrap();
        assert_eq!(dismiss, ClientMsg::TransientDismiss { transient_id: 7 });

        // PromptRequest with PromptKind::Choice + candidates.
        let choice_msg = ServerMsg::PromptRequest {
            prompt_id: 3,
            buf_id: 5,
            kind: PromptKind::Choice,
            prompt: "Checkout: ".into(),
            initial: None,
            candidates: vec!["main".into(), "feat/ios".into()],
        };
        let choice_json = serde_json::to_value(&choice_msg).unwrap();
        assert_eq!(choice_json["type"], "prompt_request");
        assert_eq!(choice_json["kind"], "choice");
        assert_eq!(choice_json["candidates"][0], "main");
        assert_eq!(
            serde_json::from_value::<ServerMsg>(choice_json).unwrap(),
            choice_msg
        );

        // TermPaste and UploadResponse wire contract.
        let paste: ClientMsg =
            serde_json::from_str(r#"{"type":"term_paste","buf_id":9,"text":"/tmp/uploaded.png"}"#)
                .unwrap();
        assert_eq!(
            paste,
            ClientMsg::TermPaste {
                buf_id: 9,
                text: "/tmp/uploaded.png".into(),
            }
        );

        let upload = UploadResponse {
            path: "/tmp/macros/uploads/abc/shot.png".into(),
            size: 1234,
            sha256: "0".repeat(64),
            markdown_src: Some("assets/shot.png".into()),
            staged: false,
        };
        let upload_json = serde_json::to_value(&upload).unwrap();
        assert_eq!(upload_json["path"], "/tmp/macros/uploads/abc/shot.png");
        assert_eq!(upload_json["size"], 1234);
        assert_eq!(upload_json["markdown_src"], "assets/shot.png");
        assert_eq!(
            serde_json::from_value::<UploadResponse>(upload_json).unwrap(),
            upload
        );
        // Legacy UploadResponse JSON without `markdown_src` / `staged` still deserializes.
        let legacy_upload: UploadResponse = serde_json::from_str(
            r#"{"path":"/tmp/x.png","size":12,"sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
        )
        .unwrap();
        assert!(legacy_upload.markdown_src.is_none());
        assert!(!legacy_upload.staged);

        // Legacy WireTermSnapshot JSON (without new optional fields) still deserializes.
        let legacy_term: WireTermSnapshot = serde_json::from_str(
            r#"{"cols":80,"rows":24,"cursor_col":0,"cursor_row":0,"cursor_visible":true,"title":"sh","exited":false,"lines":[{"row":0,"runs":[{"text":"hi"}]}]}"#,
        )
        .unwrap();
        assert_eq!(legacy_term.cols, 80);
        assert_eq!(legacy_term.cursor_shape, 0);
        assert!(legacy_term.modes.is_default());
        assert_eq!(legacy_term.scrollback_count, 0);
        assert!(legacy_term.cwd.is_none());

        // New terminal ClientMsg & ServerMsg round-trips.
        let client_msgs = vec![
            ClientMsg::TermMouse {
                buf_id: 7,
                button: 0,
                kind: 0,
                col: 12,
                row: 4,
                modifiers: 1,
            },
            ClientMsg::TermFocus {
                buf_id: 7,
                focused: true,
            },
            ClientMsg::TermScroll {
                buf_id: 7,
                req_id: 1,
                display_offset: 42,
            },
            ClientMsg::TermSearch {
                buf_id: 7,
                req_id: 2,
                query: "error".into(),
                case_sensitive: false,
            },
            ClientMsg::TermPromptNav {
                buf_id: 7,
                req_id: 3,
                direction: -1,
                current_display_offset: 0,
            },
            ClientMsg::TermResolveLink {
                buf_id: 7,
                req_id: 4,
                row: 3,
                col: 10,
                display_offset: 0,
            },
            ClientMsg::SpawnTerminal {
                name: None,
                directory: Some("/work".into()),
            },
            ClientMsg::OpenMagit {
                directory: Some("/work/repo".into()),
            },
        ];
        for m in client_msgs {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&s).unwrap(), m);
        }

        let server_msgs = vec![
            ServerMsg::TermClipboard {
                buf_id: 7,
                selection: "c".into(),
                text: "copied".into(),
            },
            ServerMsg::TermScrollbackPage {
                buf_id: 7,
                req_id: 1,
                display_offset: 10,
                scrollback_count: 100,
                lines: vec![],
                prompt_marks: vec![(0, WireTermPromptMark::Success)],
            },
            ServerMsg::TermSearchResults {
                buf_id: 7,
                req_id: 2,
                scrollback_count: 100,
                matches: vec![WireTermSearchMatch {
                    line: 5,
                    start_col: 2,
                    length: 5,
                }],
            },
            ServerMsg::TermPromptNavResult {
                buf_id: 7,
                req_id: 3,
                display_offset: Some(12),
                output: None,
                message: None,
            },
            ServerMsg::TermLinkResolved {
                buf_id: 7,
                req_id: 4,
                row: 3,
                start_col: 5,
                end_col: 15,
                target: Some(WireTermLinkTarget::File {
                    path: "/work/main.rs".into(),
                    line: Some(42),
                    col: Some(3),
                }),
            },
            ServerMsg::TextSnapshot {
                buf_id: 10,
                rev: 1,
                text: "Head: main\n".into(),
                meta: Box::new(TextMeta {
                    name: "*magit*".into(),
                    special_mode: Some("magit-status".into()),
                    read_only: true,
                    ..Default::default()
                }),
                decorations: Box::new(DecorationState {
                    line_faces: HashMap::from([(0, "magit-section-heading".into())]),
                    line_icons: HashMap::from([(1, vec![(0, "git-branch".into(), None)])]),
                    gutter_dots: HashMap::from([(2, "error".into())]),
                    diff_marks: HashMap::from([(3, "added".into())]),
                    suffixes: HashMap::from([(4, ("tag".into(), "comment".into()))]),
                    indents: HashMap::from([(5, 2)]),
                    scales: HashMap::from([(6, 1.25)]),
                    fold_markers: HashMap::from([(7, true)]),
                    ..Default::default()
                }),
            },
            ServerMsg::GridSnapshot {
                buf_id: 11,
                rev: 2,
                meta: GridMeta {
                    active_sheet: 0,
                    sheets: vec![GridSheetMeta {
                        name: "Sheet1".into(),
                        rows: 10,
                        cols: 4,
                        frozen_rows: 1,
                        frozen_cols: 0,
                        col_widths: HashMap::from([(0, 120.0), (2, 85.5)]),
                    }],
                    modified: false,
                    read_only: false,
                },
                window: GridViewportData::default(),
            },
            ServerMsg::BufferList {
                buffers: vec![],
                tab_groups: vec![WireTabGroup {
                    id: 1,
                    active: true,
                    selected_pane: 1,
                    zoomed_pane: None,
                    layout: WirePaneLayout::Split {
                        vertical: false,
                        ratio: 0.5,
                        a: Box::new(WirePaneLayout::Leaf {
                            pane_id: 0,
                            buf_id: 10,
                        }),
                        b: Box::new(WirePaneLayout::Leaf {
                            pane_id: 1,
                            buf_id: 20,
                        }),
                    },
                    directory: Some("/work/macros".into()),
                    show_non_primary: false,
                }],
            },
            ServerMsg::TabGroupsUpdated {
                tab_groups: vec![WireTabGroup {
                    id: 2,
                    active: false,
                    selected_pane: 0,
                    zoomed_pane: Some(0),
                    layout: WirePaneLayout::Leaf {
                        pane_id: 0,
                        buf_id: 30,
                    },
                    directory: None,
                    show_non_primary: true,
                }],
            },
            ServerMsg::Echo {
                message: "Compilation finished".into(),
            },
        ];
        for m in server_msgs {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&s).unwrap(), m);
        }

        // Legacy `BufferList` JSON without `tab_groups` still deserializes cleanly.
        let legacy_bl: ServerMsg =
            serde_json::from_str(r#"{"type":"buffer_list","buffers":[]}"#).unwrap();
        assert!(
            matches!(legacy_bl, ServerMsg::BufferList { buffers, tab_groups } if buffers.is_empty() && tab_groups.is_empty())
        );

        // Legacy `WireTabGroup` JSON without `show_non_primary` defaults to `false`.
        let legacy_tg: WireTabGroup = serde_json::from_str(
            r#"{"id":5,"active":true,"selected_pane":0,"layout":{"kind":"leaf","pane_id":0,"buf_id":1}}"#,
        )
        .unwrap();
        assert!(!legacy_tg.show_non_primary);

        // ClientMsg tab-group & pane mutation round-trips.
        let layout_msgs = [
            ClientMsg::SplitPane {
                tab_group_id: Some(1),
                pane_id: Some(0),
                buf_id: Some(10),
                vertical: false,
                ratio: Some(0.5),
                action: Some("term".into()),
            },
            ClientMsg::ClosePane {
                tab_group_id: Some(1),
                pane_id: 1,
            },
            ClientMsg::NewTabGroup {
                action: Some("terminal".into()),
                arg: None,
                directory: Some("/tmp".into()),
            },
            ClientMsg::CloseTabGroup { tab_group_id: 2 },
            ClientMsg::BufferScroll {
                buf_id: 10,
                tab_group_id: Some(1),
                pane_id: Some(0),
                top_line: 24.5,
                h_scroll: Some(12.0),
            },
            ClientMsg::EvalCommand {
                command: "compile".into(),
                args: vec![],
                buf_id: Some(10),
                tab_group_id: Some(1),
            },
        ];
        for m in layout_msgs {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&s).unwrap(), m);
        }

        // Golden JSON for opt-in syntax highlights & theme palette messages.
        let req_hl = ClientMsg::RequestHighlights {
            buf_id: 7,
            start_byte: 0,
            end_byte: 4096,
        };
        let req_hl_val = serde_json::to_value(&req_hl).unwrap();
        assert_eq!(req_hl_val["type"], "request_highlights");
        assert_eq!(req_hl_val["buf_id"], 7);
        assert_eq!(req_hl_val["start_byte"], 0);
        assert_eq!(req_hl_val["end_byte"], 4096);
        assert_eq!(
            serde_json::from_value::<ClientMsg>(req_hl_val).unwrap(),
            req_hl
        );

        let hl_msg = ServerMsg::SyntaxHighlights {
            buf_id: 7,
            rev: 3,
            range_start: 0,
            range_end: 18,
            spans: vec![
                WireHighlightSpan {
                    start: 0,
                    end: 2,
                    face: "keyword".into(),
                },
                WireHighlightSpan {
                    start: 3,
                    end: 7,
                    face: "function".into(),
                },
            ],
            language: Some("rust".into()),
        };
        let hl_val = serde_json::to_value(&hl_msg).unwrap();
        assert_eq!(hl_val["type"], "syntax_highlights");
        assert_eq!(hl_val["language"], "rust");
        assert_eq!(hl_val["spans"][0]["face"], "keyword");
        assert_eq!(serde_json::from_value::<ServerMsg>(hl_val).unwrap(), hl_msg);

        let mut faces = HashMap::new();
        faces.insert(
            "keyword".into(),
            WireFaceStyle {
                fg: Some("#83d6c5".into()),
                bold: true,
                ..Default::default()
            },
        );
        faces.insert(
            "spell-error".into(),
            WireFaceStyle {
                fg: Some("#f14c4c".into()),
                wavy: true,
                ..Default::default()
            },
        );
        let theme_msg = ServerMsg::ThemePalette {
            theme: Box::new(WireThemePalette {
                name: Some("macros-dark".into()),
                is_dark: true,
                background: "#18181a".into(),
                foreground: "#d8dee9".into(),
                faces,
            }),
        };
        let theme_val = serde_json::to_value(&theme_msg).unwrap();
        assert_eq!(theme_val["type"], "theme_palette");
        assert_eq!(theme_val["theme"]["name"], "macros-dark");
        assert_eq!(theme_val["theme"]["is_dark"], true);
        assert_eq!(theme_val["theme"]["faces"]["keyword"]["fg"], "#83d6c5");
        assert_eq!(theme_val["theme"]["faces"]["keyword"]["bold"], true);
        assert!(theme_val["theme"]["faces"]["keyword"].get("wavy").is_none());
        assert_eq!(
            serde_json::from_value::<ServerMsg>(theme_val).unwrap(),
            theme_msg
        );

        // Golden JSON for mobile/Duo protocol additions: BatchSubscribe, Suspend/Resume,
        // ListDirectory/DirectoryListing, ListCommands/CommandList, TermNotification,
        // and BufferSummary running/unread flags (plus legacy default deserialization).
        let legacy_summary: BufferSummary = serde_json::from_str(
            r#"{"buf_id":1,"name":"*term*","kind":"terminal","major_mode":"term-mode","modified":false,"read_only":false,"rev":0,"size_hint":24}"#,
        )
        .unwrap();
        assert!(!legacy_summary.command_running);
        assert!(!legacy_summary.has_unread);

        let mobile_client_msgs = [
            ClientMsg::BatchSubscribe {
                buffers: vec![
                    BatchSubscribeItem {
                        buf_id: 1,
                        last_seen_rev: Some(5),
                        viewport: None,
                    },
                    BatchSubscribeItem {
                        buf_id: 2,
                        last_seen_rev: None,
                        viewport: None,
                    },
                ],
            },
            ClientMsg::Suspend,
            ClientMsg::Resume,
            ClientMsg::ListDirectory {
                req_id: 10,
                path: Some("/work/src".into()),
            },
            ClientMsg::ListCommands {
                req_id: 11,
                buf_id: Some(3),
                query: Some("magit".into()),
            },
        ];
        for m in mobile_client_msgs {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ClientMsg>(&s).unwrap(), m);
        }

        let mobile_server_msgs = [
            ServerMsg::TermNotification {
                buf_id: 2,
                title: "*terminal*".into(),
                body: "cargo test — ✓ (4s)".into(),
                exit_code: Some(0),
                bell: false,
                command_running: false,
                kind: Some(WireTermNotificationKind::CommandFinished),
                notif_id: None,
                duration_ms: Some(4_000),
                urgency: None,
            },
            ServerMsg::TermNotification {
                buf_id: 3,
                title: "Claude".into(),
                body: "Needs approval".into(),
                exit_code: None,
                bell: false,
                command_running: false,
                kind: Some(WireTermNotificationKind::Desktop),
                notif_id: Some("turn-1".into()),
                duration_ms: None,
                urgency: Some(2),
            },
            ServerMsg::DirectoryListing {
                req_id: 10,
                path: "/work/src".into(),
                entries: vec![
                    WireDirEntry {
                        name: "editor".into(),
                        path: "/work/src/editor".into(),
                        is_dir: true,
                        size: 0,
                        git_status: Some(" M".into()),
                    },
                    WireDirEntry {
                        name: "main.rs".into(),
                        path: "/work/src/main.rs".into(),
                        is_dir: false,
                        size: 1234,
                        git_status: None,
                    },
                ],
            },
            ServerMsg::CommandList {
                req_id: 11,
                commands: vec![WireCommandInfo {
                    name: "magit-stage".into(),
                    doc: Some("Stage the item at point.".into()),
                    key: Some("s".into()),
                    mode: Some("magit-status".into()),
                }],
            },
        ];
        for m in mobile_server_msgs {
            let s = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ServerMsg>(&s).unwrap(), m);
        }

        // Legacy TermNotification without kind/notif_id/duration_ms/urgency still deserializes.
        let legacy_notif: ServerMsg = serde_json::from_str(
            r#"{"type":"term_notification","buf_id":2,"title":"*term*","body":"done","exit_code":0}"#,
        )
        .unwrap();
        assert_eq!(
            legacy_notif,
            ServerMsg::TermNotification {
                buf_id: 2,
                title: "*term*".into(),
                body: "done".into(),
                exit_code: Some(0),
                bell: false,
                command_running: false,
                kind: None,
                notif_id: None,
                duration_ms: None,
                urgency: None,
            }
        );
    }
}
