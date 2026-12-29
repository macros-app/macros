//! Pure-Rust model for Prose / Writer buffers (`prose-mode`):
//!
//! - [`parse`]: exact-byte-offset Markdown parser (frontmatter, headings,
//!   paragraphs with inline spans & concealment holes, blockquotes, fenced code
//!   blocks, lists, scene breaks, images, footnotes, HTML editorial notes).
//! - [`stats`]: live word/character/sentence/paragraph counts, reading time,
//!   per-section outline counts, and toggleable craft lenses (Dialogue, Rhythm,
//!   Echo / crutch words).
//! - [`cmd`]: command vocabulary bound in `scheme/prose.scm`.
//!
//! No GPUI types live here, so all parsing, offset mapping, and prose analysis
//! can be unit-tested cleanly on their own.

pub mod cmd;
pub mod image;
pub mod parse;
pub mod stats;

/// Focus-dimming mode: dims text outside the active scope so the writer stays
/// anchored in flow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusMode {
    #[default]
    Off,
    Sentence,
    Paragraph,
}

impl FocusMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Sentence,
            Self::Sentence => Self::Paragraph,
            Self::Paragraph => Self::Off,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Some(Self::Off),
            "sentence" => Some(Self::Sentence),
            "paragraph" | "para" => Some(Self::Paragraph),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Sentence => "sentence",
            Self::Paragraph => "paragraph",
        }
    }
}

/// Toggleable craft/editing visual overlay painted onto prose text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProseLens {
    #[default]
    Off,
    /// Dim narration outside quoted speech so you can read dialogue straight through.
    Dialogue,
    /// Tint sentences subtly by length (short / medium / long) to visualize cadence.
    Rhythm,
    /// Highlight repeated nearby words and common crutch/filler words.
    Echo,
}

impl ProseLens {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Dialogue,
            Self::Dialogue => Self::Rhythm,
            Self::Rhythm => Self::Echo,
            Self::Echo => Self::Off,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Some(Self::Off),
            "dialogue" | "dialog" => Some(Self::Dialogue),
            "rhythm" | "cadence" => Some(Self::Rhythm),
            "echo" | "crutch" | "style" => Some(Self::Echo),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Dialogue => "dialogue",
            Self::Rhythm => "rhythm",
            Self::Echo => "echo",
        }
    }
}

/// Persistent view preferences for a prose buffer (survives `C-c C-t` toggle
/// via `ProseStash`).
#[derive(Clone, Debug)]
pub struct ProseView {
    /// Body font family (`None` = platform editorial serif default).
    pub font_family: Option<String>,
    /// Optional explicit body font size in px (`None` = inherit the live editor
    /// font size & per-buffer text scale, changing alongside all other buffers).
    pub font_size: Option<f32>,
    /// Line-height multiplier relative to `font_size` (default `1.68`).
    pub line_height_ratio: f32,
    /// Maximum prose column width in px (default `680.0`).
    pub column_width: f32,
    /// Keep the active line pinned around ~42% down the viewport.
    pub typewriter: bool,
    /// Focus dimming scope.
    pub focus: FocusMode,
    /// Active craft lens.
    pub lens: ProseLens,
    /// Show the left outline / chapter rail when width permits.
    pub show_outline: bool,
    /// Show right-margin sidenotes (footnotes + HTML editorial comments).
    pub show_margin_notes: bool,
    /// Show the ghosty top Markdown formatting toolbar (on by default).
    pub show_toolbar: bool,
    /// Collapse YAML/TOML frontmatter into a compact header card.
    pub collapse_frontmatter: bool,
    /// Book-style first-line paragraph indents (great for chapter stories).
    pub book_indent: bool,
    /// Optional session/document word-count target (`0` = none).
    pub word_goal: usize,
    /// Vertical scroll offset in pixels.
    pub scroll_y: f32,
}

impl Default for ProseView {
    fn default() -> Self {
        Self {
            font_family: None,
            font_size: None,
            line_height_ratio: 1.65,
            column_width: 680.0,
            typewriter: false,
            focus: FocusMode::Off,
            lens: ProseLens::Off,
            show_outline: true,
            show_margin_notes: true,
            show_toolbar: true,
            collapse_frontmatter: true,
            book_indent: false,
            word_goal: 0,
            scroll_y: 0.0,
        }
    }
}
