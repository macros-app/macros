//! The prose buffer's command vocabulary: every key binding in
//! `scheme/prose.scm` (and every button in the ghosty top formatting toolbar)
//! maps to a [`ProseCmd`] here, and parameterized Scheme primitives map to
//! [`ProseOp`].

/// Nullary prose-buffer commands bound in `scheme/prose.scm` and the top toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProseCmd {
    /// Enter prose mode on the current text buffer.
    Enter,
    /// Open a fresh untitled prose buffer (`new-prose-buffer`).
    NewEmpty,
    /// Toggle between the typeset prose surface and raw Markdown (`C-c C-t`).
    ToggleView,
    /// Toggle the left outline / chapters rail (`C-c C-o`).
    ToggleOutline,
    /// Toggle right-margin sidenotes (footnotes & editorial notes).
    ToggleMarginNotes,
    /// Toggle the ghosty top Markdown formatting toolbar (`C-c C-b`).
    ToggleToolbar,
    /// Toggle typewriter scrolling (`C-c C-z`).
    ToggleTypewriter,
    /// Cycle focus mode: off → sentence → paragraph (`C-c C-f`).
    CycleFocus,
    /// Cycle prose craft lens: off → dialogue → rhythm → echo (`C-c C-l`).
    CycleLens,
    /// Toggle book-style first-line paragraph indentation (`C-c C-i`).
    ToggleBookIndent,
    /// Toggle YAML/TOML frontmatter header card expand/collapse (`C-c C-m`).
    ToggleFrontmatter,
    /// Jump to the next heading / chapter (`C-c ]`).
    NextHeading,
    /// Jump to the previous heading / chapter (`C-c [`).
    PrevHeading,
    /// Increase prose body font size.
    FontLarger,
    /// Decrease prose body font size.
    FontSmaller,
    /// Reset prose body font size to default.
    FontReset,
    // --- Markdown formatting commands (top ghost toolbar + keybindings) ---
    /// Toggle H1 (`# `) on the current line.
    Heading1,
    /// Toggle H2 (`## `) on the current line.
    Heading2,
    /// Toggle H3 (`### `) on the current line.
    Heading3,
    /// Toggle/insert bold (`**...**`).
    FormatBold,
    /// Toggle/insert italic (`*...*`).
    FormatItalic,
    /// Toggle/insert strikethrough (`~~...~~`).
    FormatStrike,
    /// Toggle/insert inline code (`` `...` ``).
    FormatInlineCode,
    /// Wrap selection or insert link (`[label](url)`).
    FormatLink,
    /// Wrap selection or insert a standalone Markdown image (`![alt](path)`).
    InsertImage,
    /// Toggle unordered bullet prefix (`- `) on the current line.
    ToggleBullet,
    /// Toggle ordered list prefix (`1. `) on the current line.
    ToggleOrdered,
    /// Toggle task checkbox prefix (`- [ ] `) on the current line.
    ToggleTask,
    /// Toggle blockquote prefix (`> `) on the current line.
    ToggleBlockquote,
    /// Insert a fenced code block (```` ``` ````).
    InsertCodeBlock,
    /// Insert an editorial scene break (`* * *`).
    InsertSceneBreak,
    /// Insert the next numbered footnote (`[^N]` + definition at bottom).
    InsertFootnote,
}

/// Every nullary prose command and its Scheme / `M-x` name.
pub const PROSE_COMMANDS: &[(&str, ProseCmd)] = &[
    ("prose-mode", ProseCmd::Enter),
    ("writer-mode", ProseCmd::Enter),
    ("new-prose-buffer", ProseCmd::NewEmpty),
    ("prose-toggle-view", ProseCmd::ToggleView),
    ("prose-toggle-outline", ProseCmd::ToggleOutline),
    ("prose-toggle-margin-notes", ProseCmd::ToggleMarginNotes),
    ("prose-toggle-toolbar", ProseCmd::ToggleToolbar),
    ("prose-toggle-typewriter", ProseCmd::ToggleTypewriter),
    ("prose-cycle-focus", ProseCmd::CycleFocus),
    ("prose-cycle-lens", ProseCmd::CycleLens),
    ("prose-toggle-book-indent", ProseCmd::ToggleBookIndent),
    ("prose-toggle-frontmatter", ProseCmd::ToggleFrontmatter),
    ("prose-next-heading", ProseCmd::NextHeading),
    ("prose-prev-heading", ProseCmd::PrevHeading),
    ("prose-font-larger", ProseCmd::FontLarger),
    ("prose-font-smaller", ProseCmd::FontSmaller),
    ("prose-font-reset", ProseCmd::FontReset),
    ("prose-heading-1", ProseCmd::Heading1),
    ("prose-heading-2", ProseCmd::Heading2),
    ("prose-heading-3", ProseCmd::Heading3),
    ("prose-bold", ProseCmd::FormatBold),
    ("prose-italic", ProseCmd::FormatItalic),
    ("prose-strike", ProseCmd::FormatStrike),
    ("prose-code", ProseCmd::FormatInlineCode),
    ("prose-link", ProseCmd::FormatLink),
    ("prose-insert-image", ProseCmd::InsertImage),
    ("prose-bullet-list", ProseCmd::ToggleBullet),
    ("prose-ordered-list", ProseCmd::ToggleOrdered),
    ("prose-task-list", ProseCmd::ToggleTask),
    ("prose-blockquote", ProseCmd::ToggleBlockquote),
    ("prose-code-block", ProseCmd::InsertCodeBlock),
    ("prose-scene-break", ProseCmd::InsertSceneBreak),
    ("prose-footnote", ProseCmd::InsertFootnote),
];

/// Parameterized prose operations exposed to Scheme (`src/script/prims/prose.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum ProseOp {
    SetFont(String),
    SetFontSize(f32),
    SetColumnWidth(f32),
    SetFocus(String),
    SetLens(String),
    SetWordGoal(usize),
    SetBookIndent(bool),
    GotoHeading(usize),
    InsertImage(String),
    OpenBuffer { name: String, text: String },
}
