//! Prose / Writer buffers for [`Editor`]: Markdown documents (blog posts,
//! essays, chapter stories) rendered on a dedicated typographic GPUI surface
//! ([`super::prose_element::ProseElement`]).
//!
//! Unlike [`HexDoc`](super::hexbuf::HexDoc) and [`GridDoc`](super::grid::GridDoc),
//! a prose buffer keeps the real UTF-8 Markdown [`Buffer`] rope on [`Document`]
//! as its single source of truth. That means Emacs, Evil, and Helix motions,
//! undo-tree, kill-ring, registers, search, narrowing, live spell checking, and
//! saving all work natively — and `C-c C-t` flips instantaneously between the
//! typeset prose view and raw Markdown without losing edits or cursor position.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use gpui::{Bounds, Context, MouseButton, Pixels, Point, px};
use highlights::highlight::{Face, Highlighter};
use ropey::Rope;

use crate::element::WrappedLine;
use crate::prose::cmd::{ProseCmd, ProseOp};
use crate::prose::parse::{
    InlineKind, ParsedProse, ProseBlock, collect_footnote_refs, parse_inline_spans, parse_markdown,
};
use crate::prose::stats::{ProseStats, compute_stats};
use crate::prose::{FocusMode, ProseLens, ProseView};

use super::*;

/// One cached Tree-sitter highlight span for a fenced code block.
pub(super) type CodeHlSpan = (Range<usize>, Option<Face>);

/// One shaped text line cached from the last [`ProseElement`] paint for exact
/// mouse hit-testing, drag selection, and visual-line up/down cursor motion.
pub(super) struct ProseLineHit {
    /// Buffer byte range of the source line (excluding trailing `\n`).
    pub range: Range<usize>,
    /// Line-relative byte ranges hidden from the shaped display text (e.g. `**`
    /// markers when the cursor is outside the span).
    pub holes: Vec<Range<usize>>,
    /// Shaped wrapped text (proportional or monospace).
    pub wrapped: WrappedLine,
    /// Screen-space top-left where `wrapped` was painted.
    pub origin: Point<Pixels>,
    /// Row line height passed to `WrappedLine` methods.
    pub line_height: Pixels,
    /// Total painted height of this wrapped line.
    pub total_height: Pixels,
}

impl ProseLineHit {
    /// Map a line-relative source byte offset into the concealed display string.
    pub fn to_display(&self, rel: usize) -> usize {
        crate::element::range_to_display(rel, &self.holes)
    }

    /// Map a byte offset in the concealed display string back to a line-relative
    /// source byte offset.
    pub fn display_to_source(&self, disp: usize) -> usize {
        let mut src = disp;
        for h in &self.holes {
            if src < h.start {
                break;
            }
            src += h.end - h.start;
        }
        src
    }

    /// Map a screen point onto a buffer byte offset within this line.
    pub fn offset_for_point(&self, pos: Point<Pixels>) -> usize {
        let local = gpui::point(pos.x - self.origin.x, pos.y - self.origin.y);
        let disp = match self
            .wrapped
            .closest_index_for_position(local, self.line_height)
        {
            Ok(i) | Err(i) => i,
        };
        let rel = self
            .display_to_source(disp)
            .min(self.range.end - self.range.start);
        self.range.start + rel
    }

    /// Screen-space top-left of the caret at buffer offset `buf_offset`.
    pub fn caret_pos(&self, buf_offset: usize) -> Option<Point<Pixels>> {
        if buf_offset < self.range.start || buf_offset > self.range.end {
            return None;
        }
        let disp = self.to_display(buf_offset - self.range.start);
        let local = self.wrapped.position_for_index(disp, self.line_height)?;
        Some(gpui::point(
            self.origin.x + local.x,
            self.origin.y + local.y,
        ))
    }
}

/// Interactive hit targets inside a painted [`ProseElement`] (outline entries,
/// frontmatter card toggle, margin sidenotes, and top ghost toolbar buttons).
#[derive(Clone, Debug)]
pub(super) enum ProseClickTarget {
    OutlineHeading {
        bounds: Bounds<Pixels>,
        offset: usize,
    },
    FrontmatterToggle {
        bounds: Bounds<Pixels>,
    },
    MarginNoteJump {
        bounds: Bounds<Pixels>,
        offset: usize,
    },
    ToolbarCmd {
        bounds: Bounds<Pixels>,
        cmd: ProseCmd,
    },
}

/// Last painted geometry of a prose pane (stored per pane on [`Editor`]).
pub(super) struct ProseGeom {
    pub y_top: f32,
    pub y_bot: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    pub settings_font_size: f32,
    pub toolbar_bounds: Option<Bounds<Pixels>>,
    pub lines: Vec<ProseLineHit>,
    pub targets: Vec<ProseClickTarget>,
}

/// Stashed prose settings saved when toggling back to raw Markdown (`C-c C-t`)
/// so toggling back into prose mode restores your font, focus, lens, outline,
/// word goal, and scroll position.
#[derive(Clone, Debug)]
pub(super) struct ProseStash {
    pub view: ProseView,
    pub prev_major: String,
    pub prev_major_lang: Option<String>,
}

/// A prose buffer's state, stored on [`Document::prose`].
pub(super) struct ProseDoc {
    pub view: ProseView,
    /// Major mode the buffer was in before entering `prose-mode` (typically
    /// `"markdown"` or `"fundamental"`), restored on `C-c C-t`.
    pub prev_major: String,
    /// Optional tree-sitter language on `prev_major`, restored on `C-c C-t`.
    pub prev_major_lang: Option<String>,
    /// Last global `font-size` observed during paint (fallback `14.0` before
    /// first paint), so `(prose-font-size)` reports the live rendered size.
    pub last_base_font_size: f32,
    /// Content hash of the buffer text when `parsed` / `stats` were last built.
    cached_hash: u64,
    /// Cached parsed Markdown AST (blocks, headings, footnotes).
    pub parsed: ParsedProse,
    /// Cached writing telemetry (word count, reading time, sentences, paragraphs).
    pub stats: ProseStats,
    /// Cached Tree-sitter highlight spans for fenced code blocks, keyed by
    /// `(language, code_text_hash)`.
    pub code_hl_cache: HashMap<(String, u64), Vec<CodeHlSpan>>,
    /// Set whenever point moves via keyboard/commands so the next paint brings
    /// the cursor into view (or pins it vertically in typewriter mode).
    pub ensure_cursor_visible: bool,
}

impl ProseDoc {
    pub fn new(prev_major: String, prev_major_lang: Option<String>, view: ProseView) -> Self {
        Self {
            view,
            prev_major,
            prev_major_lang,
            last_base_font_size: 14.0,
            cached_hash: u64::MAX,
            parsed: ParsedProse::default(),
            stats: ProseStats::default(),
            code_hl_cache: HashMap::new(),
            ensure_cursor_visible: true,
        }
    }

    /// True when `parsed` and `stats` already match `text`.
    pub fn is_fresh(&self, text: &str) -> bool {
        crate::util::content_hash(text.as_bytes()) == self.cached_hash
    }

    /// Effective rendered body font size in px, honoring explicit
    /// `view.font_size`, the live global `font-size` setting, and per-buffer
    /// text scaling (`1.2^steps`).
    pub fn effective_font_size(&self, text_scale_steps: i32) -> f32 {
        let base = self.view.font_size.unwrap_or(self.last_base_font_size);
        (base * 1.2_f32.powi(text_scale_steps)).clamp(8.0, 72.0)
    }

    /// Re-parse Markdown and recompute writing stats when `text` changed.
    pub fn sync(&mut self, text: &str) {
        let h = crate::util::content_hash(text.as_bytes());
        if h == self.cached_hash {
            return;
        }
        self.cached_hash = h;
        self.parsed = parse_markdown(text);
        self.stats = compute_stats(text, &self.parsed);
        // Keep the code-block highlight cache bounded on long sessions.
        if self.code_hl_cache.len() > 64 {
            self.code_hl_cache.clear();
        }
    }

    /// Highlight a fenced code block with the bundled Tree-sitter grammar for
    /// `lang`, caching the resulting spans by `(lang, content_hash)`.
    pub fn highlight_code(&mut self, lang: &str, code: &str) -> &[CodeHlSpan] {
        let normalized = normalize_code_lang(lang);
        let key = (
            normalized.to_string(),
            crate::util::content_hash(code.as_bytes()),
        );
        self.code_hl_cache.entry(key).or_insert_with(|| {
            if normalized.is_empty() {
                return Vec::new();
            }
            let Some(mut hl) = Highlighter::for_language(normalized) else {
                return Vec::new();
            };
            let rope = Rope::from_str(code);
            hl.set_text(&rope);
            hl.spans_in(&rope, 0..code.len())
                .into_iter()
                .map(|sp| (sp.range, sp.face))
                .collect()
        })
    }

    /// Build the read-only snapshot published to Scheme (`src/script/prims/prose.rs`).
    pub fn snapshot(&self, effective_font_size: f32) -> crate::script::ProseSnapshot {
        crate::script::ProseSnapshot {
            words: self.stats.words,
            chars: self.stats.chars,
            sentences: self.stats.sentences,
            paragraphs: self.stats.paragraphs,
            reading_minutes: self.stats.reading_minutes,
            word_goal: self.view.word_goal,
            focus: self.view.focus.as_str().to_string(),
            lens: self.view.lens.as_str().to_string(),
            typewriter: self.view.typewriter,
            outline: self.view.show_outline,
            margin_notes: self.view.show_margin_notes,
            toolbar: self.view.show_toolbar,
            book_indent: self.view.book_indent,
            font_size: effective_font_size,
            column_width: self.view.column_width,
            headings: self
                .parsed
                .headings
                .iter()
                .map(|h| (h.level, h.title.clone(), h.start, h.section_words))
                .collect(),
        }
    }
}

/// Normalize common Markdown code-fence info tags to bundled Tree-sitter language IDs.
fn normalize_code_lang(lang: &str) -> &str {
    let lower = lang.trim();
    match lower {
        "rs" | "rust" => "rust",
        "scm" | "scheme" | "steel" | "lisp" => "scheme",
        "py" | "python" => "python",
        "js" | "javascript" | "jsx" => "javascript",
        "ts" | "typescript" => "typescript",
        "tsx" => "tsx",
        "sh" | "bash" | "zsh" | "shell" => "bash",
        "go" | "golang" => "go",
        "c" => "c",
        "cpp" | "c++" | "cc" | "cxx" => "cpp",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "html" | "htm" => "html",
        "css" => "css",
        "sql" => "sql",
        "md" | "markdown" => "markdown",
        "zig" => "zig",
        "nix" => "nix",
        "lua" => "lua",
        "rb" | "ruby" => "ruby",
        "java" => "java",
        "swift" => "swift",
        "cs" | "c#" | "csharp" => "csharp",
        "kt" | "kts" | "kotlin" => "kotlin",
        "php" => "php",
        "docker" | "dockerfile" | "containerfile" => "dockerfile",
        "make" | "mk" | "makefile" => "makefile",
        "xml" | "svg" => "xml",
        "proto" | "protobuf" => "protobuf",
        "tf" | "terraform" | "hcl" => "hcl",
        "fish" => "fish",
        other => other,
    }
}

impl Editor {
    /// Whether the active buffer is in prose mode.
    pub(super) fn is_prose(&self) -> bool {
        self.active.prose.is_some()
    }

    /// Whether `doc` is a special, grid, hex, or internal log buffer that must
    /// not be converted into Prose / Writer mode.
    fn is_prose_disallowed_doc(doc: &Document) -> bool {
        doc.grid.is_some()
            || doc.hex.is_some()
            || doc.special.is_some()
            || doc.modes.major() == "messages-mode"
            || matches!(
                doc.name.as_str(),
                "*Messages*" | "*lsp-log*" | "*mcp-server*" | "*multiplexer-log*"
            )
    }

    /// Whether `doc` should show the Writer toggle icon in its pane title bar
    /// (mirrors [`Self::doc_supports_grid_toggle`]): always shown while in
    /// Writer mode, after toggling out (`prose_stash`), or for Markdown/prose
    /// buffers.
    pub(in crate::editor) fn doc_supports_prose_toggle(&self, doc: &Document) -> bool {
        if Self::is_prose_disallowed_doc(doc) {
            return false;
        }
        if doc.prose.is_some() || doc.prose_stash.is_some() {
            return true;
        }
        if matches!(doc.modes.major(), "markdown" | "prose-mode" | "prose") {
            return true;
        }
        let ext = doc
            .path
            .as_deref()
            .and_then(|p| p.extension())
            .or_else(|| {
                let bare = doc
                    .name
                    .rsplit_once('<')
                    .filter(|(_, s)| s.ends_with('>'))
                    .map_or(doc.name.as_str(), |(p, _)| p);
                std::path::Path::new(bare).extension()
            })
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        ext.is_some_and(|e| matches!(e.as_str(), "md" | "markdown" | "mdown" | "mkd" | "mkdn"))
    }

    /// Whether the editor is currently using a block cursor (Evil/Helix Normal or Visual).
    pub(super) fn uses_block_cursor(&self) -> bool {
        matches!(
            self.evil,
            EvilState::Normal | EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
        )
    }

    /// Search-query matches across `text` for live highlighting in `ProseElement`.
    pub(super) fn search_matches_in(&self, text: &str) -> Vec<Range<usize>> {
        let Some(query) = self.search_query.as_deref() else {
            return Vec::new();
        };
        if query.is_empty() {
            return Vec::new();
        }
        let mut cache = self.search_regex.borrow_mut();
        let re = if let Some((cached, r)) = cache.as_ref()
            && cached == query
        {
            r.clone()
        } else if let Ok(r) = regex::Regex::new(query) {
            *cache = Some((query.to_string(), r.clone()));
            r
        } else {
            return Vec::new();
        };
        re.find_iter(text)
            .filter(|m| m.end() > m.start())
            .map(|m| m.start()..m.end())
            .collect()
    }

    pub(super) fn pane_prose(&self, pane: usize) -> Option<&ProseDoc> {
        let name = self.pane(pane)?.buffer.clone();
        self.doc(&name)?.prose.as_deref()
    }

    pub(super) fn pane_prose_mut(&mut self, pane: usize) -> Option<&mut ProseDoc> {
        let name = self.pane(pane)?.buffer.clone();
        self.doc_mut(&name)?.prose.as_deref_mut()
    }

    /// Store the latest painted prose geometry for `pane`, and kick off async
    /// image decoding for any newly-encountered local Markdown image paths.
    pub(super) fn set_prose_geometry(
        &mut self,
        pane: usize,
        geom: ProseGeom,
        new_scroll_y: Option<f32>,
        images_to_load: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = self.pane_prose_mut(pane) {
            if geom.settings_font_size > 0.0 {
                p.last_base_font_size = geom.settings_font_size;
            }
            if let Some(y) = new_scroll_y {
                p.view.scroll_y = y;
                p.ensure_cursor_visible = false;
            }
        }
        self.prose_geom.insert(pane, geom);
        for path in images_to_load {
            if self.image_cache.contains_key(&path) || self.image_loading.contains(&path) {
                continue;
            }
            let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            if self
                .image_failed
                .get(&path)
                .is_some_and(|prev| *prev == mtime)
            {
                continue;
            }
            self.image_loading.insert(path.clone());
            let decode_path = path.clone();
            let decode = cx
                .background_executor()
                .spawn(async move { load_inline_image(&decode_path) });
            cx.spawn(async move |this, cx| {
                let decoded = decode.await;
                this.update(cx, |editor, cx| {
                    editor.image_loading.remove(&path);
                    if let Some(img) = decoded {
                        editor.image_failed.remove(&path);
                        editor.image_cache.insert(path, img);
                        cx.notify();
                    } else {
                        editor.image_failed.insert(path, mtime);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Keep the active prose document's AST and stats fresh after edits, and
    /// mark cursor visibility dirty so typing scrolls smoothly.
    pub(super) fn prose_note_activity(&mut self) {
        if let Some(p) = self.active.prose.as_deref_mut() {
            p.ensure_cursor_visible = true;
        }
    }

    /// Sync the active prose document's parsed state before publishing a Scheme
    /// snapshot (cheap no-op when content hash is unchanged).
    pub(super) fn prose_sync_active(&mut self) {
        if self.active.prose.is_some() {
            let text = self.active.buffer.full_text();
            if let Some(p) = self.active.prose.as_deref_mut() {
                p.sync(&text);
            }
        }
    }

    /// Command dispatcher for prose buffers (sits early in `COMMAND_HANDLERS`).
    pub(super) fn cmd_prose(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand as E;
        match command {
            E::Prose(cmd) => {
                self.run_prose_cmd(cmd, cx);
                Ok(())
            }
            E::ProseOp(op) => {
                self.run_prose_op(op, cx);
                Ok(())
            }
            E::ProseFindFile(path) => {
                self.prose_find_file(&path, cx);
                Ok(())
            }
            // In a prose buffer, Up/Down/PageUp/PageDown move visually through
            // soft-wrapped proportional paragraphs when layout geometry exists.
            E::NextLine if self.is_prose() => {
                if !self.prose_move_visual_line(1, cx) {
                    let o = self.line_offset(1);
                    self.goto(o, cx);
                }
                self.prose_note_activity();
                Ok(())
            }
            E::PreviousLine if self.is_prose() => {
                if !self.prose_move_visual_line(-1, cx) {
                    let o = self.line_offset(-1);
                    self.goto(o, cx);
                }
                self.prose_note_activity();
                Ok(())
            }
            E::ScrollDown if self.is_prose() => {
                self.prose_page_scroll(1.0, cx);
                Ok(())
            }
            E::ScrollUp if self.is_prose() => {
                self.prose_page_scroll(-1.0, cx);
                Ok(())
            }
            E::DeleteBackwardChar if self.is_prose() => {
                if self.prose_smart_backspace(cx) {
                    Ok(())
                } else {
                    Err(E::DeleteBackwardChar)
                }
            }
            E::BeginningOfLine if self.is_prose() => {
                let p = self.point();
                let lr = self.active.buffer.line_range_at(p);
                let line = self.active.buffer.slice_to_string(lr.clone());
                let prefix = concealed_line_prefix_len(&line);
                self.goto(lr.start + prefix, cx);
                self.prose_note_activity();
                Ok(())
            }
            E::ForwardChar if self.is_prose() => {
                self.prose_step_char(true, cx);
                Ok(())
            }
            E::BackwardChar if self.is_prose() => {
                self.prose_step_char(false, cx);
                Ok(())
            }
            other => Err(other),
        }
    }

    fn run_prose_cmd(&mut self, cmd: ProseCmd, cx: &mut Context<Self>) {
        match cmd {
            ProseCmd::Enter => self.prose_enter(cx),
            ProseCmd::NewEmpty => self.new_prose_buffer(cx),
            ProseCmd::ToggleView => self.prose_toggle_view(cx),
            ProseCmd::ToggleOutline => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.show_outline = !p.view.show_outline;
                    let on = p.view.show_outline;
                    self.echo(
                        if on {
                            "Prose outline rail on"
                        } else {
                            "Prose outline rail off"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::ToggleMarginNotes => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.show_margin_notes = !p.view.show_margin_notes;
                    let on = p.view.show_margin_notes;
                    self.echo(
                        if on {
                            "Margin sidenotes on"
                        } else {
                            "Margin sidenotes off"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::ToggleToolbar => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.show_toolbar = !p.view.show_toolbar;
                    let on = p.view.show_toolbar;
                    self.echo(
                        if on {
                            "Formatting toolbar on"
                        } else {
                            "Formatting toolbar off"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::ToggleTypewriter => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.typewriter = !p.view.typewriter;
                    p.ensure_cursor_visible = true;
                    let on = p.view.typewriter;
                    self.echo(
                        if on {
                            "Typewriter scroll on"
                        } else {
                            "Typewriter scroll off"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::CycleFocus => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.focus = p.view.focus.cycle();
                    let label = p.view.focus.as_str();
                    self.echo(format!("Focus mode: {label}"), cx);
                }
            }
            ProseCmd::CycleLens => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.lens = p.view.lens.cycle();
                    let label = p.view.lens.as_str();
                    self.echo(format!("Prose lens: {label}"), cx);
                }
            }
            ProseCmd::ToggleBookIndent => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.book_indent = !p.view.book_indent;
                    let on = p.view.book_indent;
                    self.echo(
                        if on {
                            "Book paragraph indents on"
                        } else {
                            "Book paragraph indents off"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::ToggleFrontmatter => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.collapse_frontmatter = !p.view.collapse_frontmatter;
                    let collapsed = p.view.collapse_frontmatter;
                    self.echo(
                        if collapsed {
                            "Frontmatter collapsed to header card"
                        } else {
                            "Frontmatter expanded for editing"
                        },
                        cx,
                    );
                }
            }
            ProseCmd::NextHeading => self.prose_jump_heading(true, cx),
            ProseCmd::PrevHeading => self.prose_jump_heading(false, cx),
            ProseCmd::FontLarger => {
                self.apply_command(
                    EditorCommand::EmacsInput(crate::editor::EmacsInputCmd::TextScale(
                        crate::editor::emacs_input::ScaleStep::Increase,
                    )),
                    cx,
                );
            }
            ProseCmd::FontSmaller => {
                self.apply_command(
                    EditorCommand::EmacsInput(crate::editor::EmacsInputCmd::TextScale(
                        crate::editor::emacs_input::ScaleStep::Decrease,
                    )),
                    cx,
                );
            }
            ProseCmd::FontReset => {
                if let Some(p) = self.active.prose.as_deref_mut() {
                    p.view.font_size = None;
                }
                self.apply_command(
                    EditorCommand::EmacsInput(crate::editor::EmacsInputCmd::TextScale(
                        crate::editor::emacs_input::ScaleStep::Reset,
                    )),
                    cx,
                );
            }
            ProseCmd::Heading1 => self.prose_toggle_heading(1, cx),
            ProseCmd::Heading2 => self.prose_toggle_heading(2, cx),
            ProseCmd::Heading3 => self.prose_toggle_heading(3, cx),
            ProseCmd::FormatBold => self.prose_toggle_inline("**", cx),
            ProseCmd::FormatItalic => self.prose_toggle_inline("*", cx),
            ProseCmd::FormatStrike => self.prose_toggle_inline("~~", cx),
            ProseCmd::FormatInlineCode => self.prose_toggle_inline("`", cx),
            ProseCmd::FormatLink => self.prose_insert_link(cx),
            ProseCmd::InsertImage => self.prose_insert_image_snippet(cx),
            ProseCmd::ToggleBullet => self.prose_toggle_line_prefix("- ", cx),
            ProseCmd::ToggleOrdered => self.prose_toggle_line_prefix("1. ", cx),
            ProseCmd::ToggleTask => self.prose_toggle_line_prefix("- [ ] ", cx),
            ProseCmd::ToggleBlockquote => self.prose_toggle_line_prefix("> ", cx),
            ProseCmd::InsertCodeBlock => self.prose_insert_code_block(cx),
            ProseCmd::InsertSceneBreak => self.prose_insert_scene_break(cx),
            ProseCmd::InsertFootnote => self.prose_insert_footnote(cx),
        }
        cx.notify();
    }

    // --- Markdown formatting commands ---------------------------------------

    /// Toggle heading `level` (`# `, `## `, `### `) on the current line,
    /// handling indented ATX headings (`  # Title`) and bare headings (`#`).
    fn prose_toggle_heading(&mut self, level: usize, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let point = self.point();
        let lr = self.active.buffer.line_range_at(point);
        let line = self.active.buffer.slice_to_string(lr.clone());
        let (existing_level, existing_len) = crate::prose::parse::parse_atx_heading(&line)
            .map_or((0usize, 0usize), |(l, len)| (l as usize, len));
        let want = if existing_level == level && existing_len > 0 {
            String::new()
        } else {
            format!("{} ", "#".repeat(level))
        };
        let delta = want.len() as isize - existing_len as isize;
        self.edit(lr.start..(lr.start + existing_len), &want);
        let next_pos = if point <= lr.start + existing_len {
            lr.start + want.len()
        } else {
            (point as isize + delta).max(lr.start as isize) as usize
        };
        self.move_to(next_pos.min(self.active.buffer.len()), cx);
        self.prose_note_activity();
    }

    /// Active selection range for prose formatting commands, honoring Evil /
    /// Helix inclusive Visual selections via [`Self::visual_region`].
    fn prose_active_selection(&self) -> (Range<usize>, bool) {
        if matches!(self.evil, EvilState::Visual | EvilState::VisualLine) {
            (self.visual_region(), self.evil == EvilState::Visual)
        } else {
            (self.active.selected_range.clone(), false)
        }
    }

    /// Restore an exclusive selection `range` after an inline formatting edit,
    /// converting back to Evil's inclusive `selected_range` when `evil_visual`.
    fn prose_restore_selection(&mut self, range: Range<usize>, evil_visual: bool) {
        if evil_visual && range.start < range.end {
            let end = self.active.buffer.prev_grapheme(range.end).max(range.start);
            self.active.selected_range = range.start..end;
        } else {
            self.active.selected_range = range;
        }
        self.active.selection_reversed = false;
    }

    /// Wrap or unwrap the selection with `delim`, or toggle/insert `delim` at
    /// point cleanly (respecting bold+italic `*` vs `**` nesting and `_`/`__`
    /// underscore emphasis).
    fn prose_toggle_inline(&mut self, delim: &str, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let (sel, evil_visual) = self.prose_active_selection();
        let dlen = delim.len();
        if sel.start < sel.end {
            let selected = self.active.buffer.slice_to_string(sel.clone());
            // Case 1: selection itself includes the surrounding delimiters.
            if selected.len() >= dlen * 2 && delim_wraps_inner(&selected, delim) {
                let inner = selected[dlen..selected.len() - dlen].to_string();
                let ilen = inner.len();
                self.edit(sel.clone(), &inner);
                self.prose_restore_selection(sel.start..(sel.start + ilen), evil_visual);
                self.prose_note_activity();
                cx.notify();
                return;
            }
            // Case 2: delimiters sit immediately outside the selection.
            let buf_len = self.active.buffer.len();
            if sel.start >= dlen && sel.end + dlen <= buf_len {
                let lr = self.active.buffer.line_range_at(sel.start);
                if sel.start >= lr.start + dlen && sel.end + dlen <= lr.end {
                    let line = self.active.buffer.slice_to_string(lr.clone());
                    let rel_s = sel.start - lr.start;
                    let rel_e = sel.end - lr.start;
                    if delim_wraps_outside(&line, rel_s, rel_e, delim) {
                        let outer_range = (sel.start - dlen)..(sel.end + dlen);
                        self.edit(outer_range, &selected);
                        self.prose_restore_selection(
                            (sel.start - dlen)..(sel.end - dlen),
                            evil_visual,
                        );
                        self.prose_note_activity();
                        cx.notify();
                        return;
                    }
                }
            }
            // Wrap selection and keep inner text selected.
            let wrapped = format!("{delim}{selected}{delim}");
            self.edit(sel.clone(), &wrapped);
            self.prose_restore_selection((sel.start + dlen)..(sel.end + dlen), evil_visual);
            self.prose_note_activity();
            cx.notify();
        } else {
            let p = self.point();
            let lr = self.active.buffer.line_range_at(p);
            let line = self.active.buffer.slice_to_string(lr.clone());
            let rel = p.saturating_sub(lr.start);

            // Case A: cursor sits right inside an empty armed pair (e.g. `**|**`):
            // remove the pair to disarm formatting cleanly.
            if rel >= dlen
                && rel + dlen <= line.len()
                && line.is_char_boundary(rel - dlen)
                && line.is_char_boundary(rel + dlen)
                && &line[rel - dlen..rel] == delim
                && &line[rel..rel + dlen] == delim
            {
                self.edit((p - dlen)..(p + dlen), "");
                self.move_to(p - dlen, cx);
                self.prose_note_activity();
                return;
            }

            // Case B: cursor sits inside or at the closing boundary of an
            // existing inline span matching `delim`.
            for sp in parse_inline_spans(&line, lr.start) {
                if !span_matches_delim(sp.kind, delim) {
                    continue;
                }
                // Right before the closing delimiter (`**hello|**` or `***hello|***`):
                // step cleanly past the full closing delimiter to exit formatting.
                if p == sp.content.end {
                    self.move_to(sp.full.end, cx);
                    self.prose_note_activity();
                    return;
                }
                // Strictly inside the span (`**he|llo**`): unwrap the matching
                // delimiter pair in one undo step, keeping cursor in place.
                if p >= sp.content.start && p < sp.content.end {
                    let open_start = sp.full.start;
                    let close_end = sp.full.end;
                    self.begin_undo_group();
                    self.edit((close_end - dlen)..close_end, "");
                    self.edit(open_start..(open_start + dlen), "");
                    self.end_undo_group();
                    self.move_to(p.saturating_sub(dlen), cx);
                    self.prose_note_activity();
                    return;
                }
            }

            let pair = format!("{delim}{delim}");
            self.edit(p..p, &pair);
            self.move_to(p + dlen, cx);
            self.prose_note_activity();
        }
    }

    /// Wrap selection as `[selection]()` (cursor inside `()`) or insert `[]()`
    /// (cursor inside `[]`).
    fn prose_insert_link(&mut self, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let (sel, _) = self.prose_active_selection();
        if sel.start < sel.end {
            let label = self.active.buffer.slice_to_string(sel.clone());
            let llen = label.len();
            let replacement = format!("[{label}]()");
            self.edit(sel.clone(), &replacement);
            if matches!(self.evil, EvilState::Visual | EvilState::VisualLine) {
                self.evil = EvilState::Normal;
            }
            self.move_to(sel.start + llen + 3, cx);
        } else {
            let p = self.point();
            self.edit(p..p, "[]()");
            self.move_to(p + 1, cx);
        }
        self.prose_note_activity();
    }

    /// Wrap selection as `![selection]()` or insert a standalone `![]()` block
    /// with the cursor inside `()` ready for a path.
    fn prose_insert_image_snippet(&mut self, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let (sel, _) = self.prose_active_selection();
        if sel.start < sel.end {
            let alt = self.active.buffer.slice_to_string(sel.clone());
            let alen = alt.len();
            let replacement = format!("![{alt}]()");
            self.edit(sel.clone(), &replacement);
            if matches!(self.evil, EvilState::Visual | EvilState::VisualLine) {
                self.evil = EvilState::Normal;
            }
            self.move_to(sel.start + alen + 4, cx);
            self.prose_note_activity();
            return;
        }
        let (insert_range, prefix, suffix) = self.prose_standalone_block_slot(self.point());
        let full = format!("{prefix}![](){suffix}");
        self.edit(insert_range.clone(), &full);
        self.move_to(insert_range.start + prefix.len() + 4, cx);
        self.prose_note_activity();
    }

    /// Insert one or more dropped (or picked) image files into the active prose
    /// buffer as standalone Markdown image blocks (`![](relative/path)`),
    /// preferring relative paths when appropriate.
    pub(in crate::editor) fn prose_drop_images(
        &mut self,
        paths: &[&PathBuf],
        drop_pos: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if self.active.read_only || paths.is_empty() {
            return;
        }
        let anchor = drop_pos
            .filter(|pos| {
                self.prose_geom.get(&self.selected_pane).is_some_and(|g| {
                    let y = f32::from(pos.y);
                    y >= g.y_top && y <= g.y_bot
                })
            })
            .and_then(|pos| self.prose_offset_at(self.selected_pane, pos))
            .unwrap_or_else(|| self.point());

        // Remote multiplexed Writer buffer: upload the local image bytes to the
        // host (placing beside saved buffers, or staging for relocation on save)
        // instead of inserting an unreachable client-local path.
        if let Some(remote) = self.active.remote.clone() {
            let owned: Vec<PathBuf> = paths.iter().map(|p| (*p).clone()).collect();
            self.multiplexer_client_upload_prose_images(*remote, owned, anchor, cx);
            return;
        }

        let doc_path = self.active.path.clone();
        let formatted_srcs: Vec<String> = paths
            .iter()
            .map(|path| crate::prose::image::format_markdown_image_path(doc_path.as_deref(), path))
            .collect();

        self.prose_insert_formatted_images(&formatted_srcs, anchor, cx);
        if formatted_srcs.len() == 1 {
            self.echo(format!("Inserted image: {}", formatted_srcs[0]), cx);
        } else {
            self.echo(format!("Inserted {} images", formatted_srcs.len()), cx);
        }
        cx.notify();
    }

    /// Splice pre-formatted Markdown image destinations (`assets/shot.png`, etc.)
    /// as standalone image blocks near `anchor`, placing the cursor inside
    /// `![|](src)` for single-image drops or right after the last image for batches.
    pub(in crate::editor) fn prose_insert_formatted_images(
        &mut self,
        formatted_srcs: &[String],
        anchor: usize,
        cx: &mut Context<Self>,
    ) {
        if self.active.read_only || formatted_srcs.is_empty() {
            return;
        }
        let snippets: Vec<String> = formatted_srcs
            .iter()
            .map(|src| crate::prose::image::format_markdown_image("", src))
            .collect();

        let (insert_range, prefix, suffix) = self.prose_standalone_block_slot(anchor);
        let body = snippets.join("\n\n");
        let full = format!("{prefix}{body}{suffix}");
        self.edit(insert_range.clone(), &full);

        // Single image: place cursor inside `![|](src)` so the user can type a
        // caption right away; multiple images: place cursor after the last one.
        let next_pos = if formatted_srcs.len() == 1 {
            insert_range.start + prefix.len() + 2
        } else {
            insert_range.start + prefix.len() + body.len()
        };
        self.move_to(next_pos.min(self.active.buffer.len()), cx);
        self.prose_note_activity();
    }

    /// Insert an image file chosen by path (e.g. from `prose-insert-image-prompt`).
    fn prose_insert_image_file(&mut self, input: &str, cx: &mut Context<Self>) {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = PathBuf::from(expand_path(trimmed));
        self.prose_drop_images(&[&path], None, cx);
    }

    /// Compute `(replace_range, prefix, suffix)` to splice a standalone block
    /// (such as an image) near `anchor` with clean single-blank-line padding
    /// and never producing triple newlines.
    fn prose_standalone_block_slot(
        &self,
        anchor: usize,
    ) -> (Range<usize>, &'static str, &'static str) {
        let buf_len = self.active.buffer.len();
        let clamped = anchor.min(buf_len);
        let lr = self.active.buffer.line_range_at(clamped);
        let line = self.active.buffer.slice_to_string(lr.clone());
        let insert_range = if line.trim().is_empty() {
            lr.start..lr.end
        } else {
            lr.end..lr.end
        };

        let prefix = if insert_range.start == 0 {
            ""
        } else {
            let prev_start = insert_range.start.saturating_sub(2);
            let before = self
                .active
                .buffer
                .slice_to_string(prev_start..insert_range.start);
            if before == "\n\n" {
                ""
            } else if before.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            }
        };

        let suffix = if insert_range.end >= buf_len {
            ""
        } else {
            let next_end = (insert_range.end + 2).min(buf_len);
            let after = self
                .active
                .buffer
                .slice_to_string(insert_range.end..next_end);
            if after == "\n\n" || after == "\n" {
                ""
            } else if after.starts_with('\n') {
                "\n"
            } else {
                "\n\n"
            }
        };

        (insert_range, prefix, suffix)
    }

    /// Toggle or swap a line-level Markdown prefix (`- `, `1. `, `- [ ] `, `> `),
    /// handling indented list items cleanly.
    fn prose_toggle_line_prefix(&mut self, target: &str, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let point = self.point();
        let lr = self.active.buffer.line_range_at(point);
        let line = self.active.buffer.slice_to_string(lr.clone());
        let (indent, marker_len) = block_prefix_info(&line);
        let existing = &line[indent..indent + marker_len];

        let toggling_off = existing == target
            || (target == "- [ ] " && (existing == "- [x] " || existing == "- [X] "));

        let (replace_range, replacement) = if toggling_off {
            (lr.start..(lr.start + indent + marker_len), "")
        } else if marker_len > 0 {
            // Preserve indentation when swapping between list/quote prefixes.
            (
                (lr.start + indent)..(lr.start + indent + marker_len),
                target,
            )
        } else {
            (lr.start..lr.start, target)
        };
        let old_len = replace_range.end - replace_range.start;
        let delta = replacement.len() as isize - old_len as isize;
        let replace_end = replace_range.end;
        let replace_start = replace_range.start;
        self.edit(replace_range, replacement);
        let next_pos = if point <= replace_end {
            replace_start + replacement.len()
        } else {
            (point as isize + delta).max(lr.start as isize) as usize
        };
        self.move_to(next_pos.min(self.active.buffer.len()), cx);
        self.prose_note_activity();
    }

    /// Insert a fenced code block and place the cursor inside the code body
    /// (since opening/closing fences stay hidden in writer mode).
    fn prose_insert_code_block(&mut self, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let p = self.point();
        let lr = self.active.buffer.line_range_at(p);
        let line_empty = self
            .active
            .buffer
            .slice_to_string(lr.clone())
            .trim()
            .is_empty();
        let (insert_at, snippet, cursor_rel) = if line_empty {
            (lr.start, "```\n\n```", 4)
        } else {
            (lr.end, "\n\n```\n\n```", 6)
        };
        self.edit(insert_at..insert_at, snippet);
        self.move_to(insert_at + cursor_rel, cx);
        self.prose_note_activity();
    }

    /// Insert an editorial scene break (`* * *`) and move to a fresh paragraph below.
    fn prose_insert_scene_break(&mut self, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        let p = self.point();
        let lr = self.active.buffer.line_range_at(p);
        let line_empty = self
            .active
            .buffer
            .slice_to_string(lr.clone())
            .trim()
            .is_empty();
        let (insert_at, snippet) = if line_empty {
            (lr.start, "* * *\n\n")
        } else {
            (lr.end, "\n\n* * *\n\n")
        };
        self.edit(insert_at..insert_at, snippet);
        self.move_to(insert_at + snippet.len(), cx);
        self.prose_note_activity();
    }

    /// Insert the next unused numbered footnote (`[^N]`) at point and append its
    /// definition (`[^N]: `) at the bottom of the buffer.
    fn prose_insert_footnote(&mut self, cx: &mut Context<Self>) {
        if self.active.read_only {
            return;
        }
        self.prose_sync_active();
        let text = self.active.buffer.full_text();
        let mut used_ids: std::collections::HashSet<String> = self
            .active
            .prose
            .as_deref()
            .map(|p| p.parsed.footnotes.keys().cloned().collect())
            .unwrap_or_default();
        for line in text.lines() {
            for id in collect_footnote_refs(line) {
                used_ids.insert(id);
            }
        }
        let mut next_id = 1usize;
        while used_ids.contains(&next_id.to_string()) {
            next_id += 1;
        }

        let p = self.point();
        let ref_txt = format!("[^{next_id}]");
        self.push_mark_quietly(p + ref_txt.len());
        self.begin_undo_group();
        self.edit(p..p, &ref_txt);
        let end = self.active.buffer.len();
        let sep = if end == 0
            || (end >= 2 && self.active.buffer.slice_to_string((end - 2)..end) == "\n\n")
        {
            ""
        } else if self.active.buffer.slice_to_string((end - 1)..end) == "\n" {
            "\n"
        } else {
            "\n\n"
        };
        let def_txt = format!("{sep}[^{next_id}]: ");
        self.edit(end..end, &def_txt);
        self.end_undo_group();
        self.move_to(end + def_txt.len(), cx);
        self.prose_note_activity();
        self.echo(format!("Inserted footnote [^{next_id}]"), cx);
    }

    fn run_prose_op(&mut self, op: ProseOp, cx: &mut Context<Self>) {
        if let ProseOp::OpenBuffer { name, text } = op {
            self.prose_open_buffer(name, text, cx);
            return;
        }
        if self.active.prose.is_none() {
            self.prose_enter(cx);
        }
        let Some(p) = self.active.prose.as_deref_mut() else {
            return;
        };
        match op {
            ProseOp::SetFont(family) => {
                let trimmed = family.trim().to_string();
                p.view.font_family = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.clone())
                };
                self.echo(
                    if trimmed.is_empty() {
                        "Prose font reset to default".to_string()
                    } else {
                        format!("Prose font: {trimmed}")
                    },
                    cx,
                );
            }
            ProseOp::SetFontSize(sz) => {
                p.view.font_size = if sz <= 0.0 {
                    None
                } else {
                    Some(sz.clamp(8.0, 48.0))
                };
                self.clear_active_text_scale();
            }
            ProseOp::SetColumnWidth(w) => {
                p.view.column_width = w.clamp(420.0, 1200.0);
            }
            ProseOp::SetFocus(name) => {
                if let Some(mode) = FocusMode::parse(&name) {
                    p.view.focus = mode;
                    self.echo(format!("Focus mode: {}", mode.as_str()), cx);
                } else {
                    self.echo(
                        format!(
                            "Unknown focus mode {:?} (expected off, sentence, or paragraph)",
                            name.trim()
                        ),
                        cx,
                    );
                }
            }
            ProseOp::SetLens(name) => {
                if let Some(lens) = ProseLens::parse(&name) {
                    p.view.lens = lens;
                    self.echo(format!("Prose lens: {}", lens.as_str()), cx);
                } else {
                    self.echo(
                        format!(
                            "Unknown prose lens {:?} (expected off, dialogue, rhythm, or echo)",
                            name.trim()
                        ),
                        cx,
                    );
                }
            }
            ProseOp::SetWordGoal(goal) => {
                p.view.word_goal = goal;
                if goal == 0 {
                    self.echo("Prose word goal cleared", cx);
                } else {
                    self.echo(format!("Prose word goal: {goal} words"), cx);
                }
            }
            ProseOp::SetBookIndent(enabled) => {
                p.view.book_indent = enabled;
                self.echo(
                    if enabled {
                        "Book paragraph indents on"
                    } else {
                        "Book paragraph indents off"
                    },
                    cx,
                );
            }
            ProseOp::GotoHeading(index) => {
                self.prose_sync_active();
                let target = self
                    .active
                    .prose
                    .as_deref()
                    .and_then(|p| p.parsed.headings.get(index))
                    .map(|h| h.content_start);
                if let Some(off) = target {
                    self.goto(off, cx);
                    self.prose_note_activity();
                }
            }
            ProseOp::InsertImage(path) => {
                self.prose_insert_image_file(&path, cx);
            }
            ProseOp::OpenBuffer { .. } => unreachable!(),
        }
        cx.notify();
    }

    /// Turn the active text buffer into a Prose buffer (`M-x prose-mode`).
    pub(super) fn prose_enter(&mut self, cx: &mut Context<Self>) {
        if Self::is_prose_disallowed_doc(&self.active) {
            self.echo(
                "Cannot enter prose mode in a special/grid/hex/log buffer",
                cx,
            );
            return;
        }
        if self.active.prose.is_some() {
            self.echo("Already in prose mode (C-c C-t for raw Markdown)", cx);
            return;
        }
        let (view, prev_major, prev_major_lang) = match self.active.prose_stash.take() {
            Some(stash) => (stash.view, stash.prev_major, stash.prev_major_lang),
            None => (
                ProseView::default(),
                self.active.modes.major().to_string(),
                self.active.modes.active_language().map(str::to_string),
            ),
        };
        let mut pdoc = ProseDoc::new(prev_major, prev_major_lang, view);
        let text = self.active.buffer.full_text();
        pdoc.sync(&text);
        self.completion_popup = None;
        self.completion_popup_hit = None;
        self.completion_auto_pending = false;
        self.completion_stamp = None;
        self.active.prose = Some(Box::new(pdoc));
        let minors = self.active.modes.minor_modes_cloned();
        let mut stack = crate::mode::ModeStack::with_major(crate::mode::Mode::new("prose-mode"));
        for m in minors {
            if m.name != "prose-text-mode" {
                stack.push(m);
            }
        }
        self.active.modes = stack;
        self.active.hooks_ran = false;
        self.run_mode_hooks_once(cx);
        self.multiplexer_host_on_buffer_updated(self.active.id);
        self.echo("Prose mode (C-c C-t for raw Markdown)", cx);
        cx.notify();
    }

    /// `C-c C-t`: flip between Prose view and raw Markdown, preserving edits,
    /// cursor position, undo history, and prose view settings.
    pub(super) fn prose_toggle_view(&mut self, cx: &mut Context<Self>) {
        if let Some(pdoc) = self.active.prose.take() {
            let prev_major = if pdoc.prev_major.is_empty() || pdoc.prev_major == "prose-mode" {
                "markdown".to_string()
            } else {
                pdoc.prev_major.clone()
            };
            let prev_major_lang = pdoc.prev_major_lang.clone();
            self.active.prose_stash = Some(Box::new(ProseStash {
                view: pdoc.view,
                prev_major: prev_major.clone(),
                prev_major_lang: prev_major_lang.clone(),
            }));
            self.prose_geom.remove(&self.selected_pane);
            let minors = self.active.modes.minor_modes_cloned();
            let mut stack = if prev_major == "fundamental" {
                crate::mode::ModeStack::fundamental()
            } else {
                let mut mode = crate::mode::Mode::new(prev_major.clone());
                if let Some(lang) = prev_major_lang {
                    mode = mode.with_language(lang);
                } else if prev_major == "markdown" {
                    mode = mode.with_language("markdown");
                }
                crate::mode::ModeStack::with_major(mode)
            };
            for m in minors {
                if m.name != "prose-text-mode" {
                    stack.push(m);
                }
            }
            // Bind `C-c C-t` back to `prose-toggle-view` when returning to a
            // non-Markdown mode (otherwise `fundamental` maps `C-c C-t` to `term`).
            if prev_major != "markdown" {
                stack.push(crate::mode::Mode {
                    name: "prose-text-mode".into(),
                    language: None,
                    minor: true,
                    lighter: Some("prose-raw".into()),
                });
            }
            self.active.modes = stack;
            self.active.hooks_ran = false;
            self.parse_full();
            self.ensure_cursor_visible();
            self.run_mode_hooks_once(cx);
            self.multiplexer_host_on_buffer_updated(self.active.id);
            self.echo(
                "Raw Markdown view (C-c C-t or M-x prose-mode for prose)",
                cx,
            );
            cx.notify();
        } else {
            self.prose_enter(cx);
        }
    }

    /// Create a fresh empty Prose Writer buffer (`untitled.md`, `untitled<2>.md`, …).
    pub(crate) fn new_prose_buffer(&mut self, cx: &mut Context<Self>) {
        let mut n = 1;
        let name = loop {
            let candidate = if n == 1 {
                "untitled.md".to_string()
            } else {
                format!("untitled<{n}>.md")
            };
            if !self.has_buffer(&candidate) {
                break candidate;
            }
            n += 1;
        };
        self.prose_open_buffer(name, String::new(), cx);
    }

    /// Create (or switch to and populate) a named editable buffer in prose mode.
    pub(super) fn prose_open_buffer(&mut self, name: String, text: String, cx: &mut Context<Self>) {
        if self.doc(&name).is_some() {
            self.switch_to_buffer(&name, cx);
            let len = self.active.buffer.len();
            self.edit(0..len, &text);
            self.move_to(0, cx);
            if self.active.prose.is_none() {
                self.prose_enter(cx);
            } else {
                self.prose_sync_active();
                cx.notify();
            }
            return;
        }
        let mut doc = make_document(name, None, &text);
        let mut pdoc = ProseDoc::new(
            "markdown".to_string(),
            Some("markdown".to_string()),
            ProseView::default(),
        );
        pdoc.sync(&text);
        doc.prose = Some(Box::new(pdoc));
        doc.modes = crate::mode::ModeStack::with_major(crate::mode::Mode::new("prose-mode"));
        let new_id = doc.id;
        self.switch_to_doc(doc);
        self.after_activation(true, cx);
        self.move_to(0, cx);
        self.multiplexer_host_on_buffer_added(new_id);
        cx.notify();
    }

    /// `(prose-find-file path)`: open `path` and switch it directly into prose mode.
    pub(super) fn prose_find_file(&mut self, input: &str, cx: &mut Context<Self>) {
        let path = PathBuf::from(expand_path(input.trim()));
        if path.as_os_str().is_empty() {
            return;
        }
        let path = crate::remote::canonical(&path).unwrap_or(path);
        let identity = super::buffers::file_identity(&path);
        if self.switch_to_visiting(&identity, cx) {
            if self.active.prose.is_none()
                && self.active.grid.is_none()
                && self.active.hex.is_none()
                && self.active.special.is_none()
            {
                self.prose_enter(cx);
            }
            return;
        }
        if path.is_dir() {
            self.echo(format!("{} is a directory", path.display()), cx);
            return;
        }
        self.prose_forced.insert(identity.clone());
        if !self.pending_opens.insert(identity.clone()) {
            return;
        }
        let name = path.file_name().map_or_else(
            || input.trim().to_string(),
            |f| f.to_string_lossy().into_owned(),
        );
        self.read_and_open(name, path, identity, false, cx);
    }

    /// Smart Backspace in writer mode: when markers are hidden, Backspace at
    /// the start of a heading/list/quote removes the hidden prefix cleanly,
    /// Backspace inside an empty armed inline pair (`**|**` / `*|*`) removes
    /// the whole pair, and Backspace on a sole empty line inside a fenced code
    /// block removes the empty code block cleanly.
    fn prose_smart_backspace(&mut self, cx: &mut Context<Self>) -> bool {
        if self.active.read_only
            || self.active.selected_range.start < self.active.selected_range.end
        {
            return false;
        }
        let p = self.point();

        // 0. Inside an empty fenced code block (` ```\n|\n``` `): remove the whole
        // empty code block so the cursor doesn't get trapped on a hidden fence.
        self.prose_sync_active();
        let empty_code_range = self.active.prose.as_deref().and_then(|pd| {
            pd.parsed.blocks.iter().find_map(|b| {
                if let ProseBlock::CodeBlock {
                    open_fence,
                    close_fence: Some(cf),
                    code_lines,
                    ..
                } = b
                    && code_lines.len() == 1
                    && code_lines[0].is_empty()
                    && p == code_lines[0].start
                {
                    Some(open_fence.start..cf.end)
                } else {
                    None
                }
            })
        });
        if let Some(cr) = empty_code_range {
            self.edit(cr.clone(), "");
            self.move_to(cr.start, cx);
            self.prose_note_activity();
            return true;
        }

        let lr = self.active.buffer.line_range_at(p);
        let line = self.active.buffer.slice_to_string(lr.clone());
        let rel = p.saturating_sub(lr.start);

        // 1. Right after a hidden heading or list/quote prefix: clear the whole prefix.
        let block_prefix = concealed_line_prefix_len(&line);
        if block_prefix > 0 && rel == block_prefix {
            self.edit(lr.start..(lr.start + block_prefix), "");
            self.move_to(lr.start, cx);
            self.prose_note_activity();
            return true;
        }

        // 2. Inside an empty armed inline delimiter pair (`**|**`, `~~|~~`, `` `|` ``, `*|*`):
        // remove both sides at once.
        for delim in ["***", "**", "~~", "`", "*"] {
            let d = delim.len();
            if rel >= d
                && rel + d <= line.len()
                && line.is_char_boundary(rel - d)
                && line.is_char_boundary(rel + d)
                && &line[rel - d..rel] == delim
                && &line[rel..rel + d] == delim
            {
                self.edit((p - d)..(p + d), "");
                self.move_to(p - d, cx);
                self.prose_note_activity();
                return true;
            }
        }
        false
    }

    /// Move one visible grapheme left or right, skipping over concealed
    /// Markdown delimiter holes and hidden code-block fences so cursor motion
    /// never stalls or vanishes invisibly.
    fn prose_step_char(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.prose_sync_active();
        let cur = self.point();
        let mut next = if forward {
            self.active.buffer.next_grapheme(cur)
        } else {
            self.active.buffer.prev_grapheme(cur)
        };

        // 1. Skip hidden code-block opening/closing fences in both directions.
        next = self.prose_skip_hidden_fence(next, cur, forward);

        // 2. Skip concealed inline and line-leading prefix holes.
        let lr = self.active.buffer.line_range_at(next);
        let holes_for_line = self
            .prose_geom
            .get(&self.selected_pane)
            .and_then(|g| {
                g.lines
                    .iter()
                    .find(|l| next >= l.range.start && next <= l.range.end)
            })
            .map(|hit| (hit.range.start, hit.holes.clone()))
            .unwrap_or_else(|| {
                let line = self.active.buffer.slice_to_string(lr.clone());
                let pfx = concealed_line_prefix_len(&line);
                let holes: Vec<Range<usize>> = if pfx > 0 {
                    std::iter::once(0..pfx).collect()
                } else {
                    Vec::new()
                };
                (lr.start, holes)
            });

        let (line_start, holes) = holes_for_line;
        let rel = next.saturating_sub(line_start);
        for h in &holes {
            if forward && rel >= h.start && rel < h.end {
                next = line_start + h.end;
                break;
            }
            if !forward && rel > h.start && rel <= h.end {
                if h.start == 0 {
                    if line_start > 0 {
                        let prev = self.active.buffer.prev_grapheme(line_start);
                        next = self.prose_skip_hidden_fence(prev, cur, false);
                    } else {
                        // Line 0 heading/list/quote: stay at start of visible content.
                        next = line_start + h.end;
                    }
                } else {
                    next = line_start + h.start;
                }
                break;
            }
        }
        self.goto(next, cx);
        self.prose_note_activity();
    }

    /// If `pos` lands inside a hidden `CodeBlock` opening or closing fence line,
    /// advance cleanly past the fence in `forward` direction.
    fn prose_skip_hidden_fence(&self, pos: usize, fallback: usize, forward: bool) -> usize {
        let Some(pd) = self.active.prose.as_deref() else {
            return pos;
        };
        let buf_len = self.active.buffer.len();
        for b in &pd.parsed.blocks {
            let ProseBlock::CodeBlock {
                open_fence,
                close_fence,
                code_lines,
                range,
                ..
            } = b
            else {
                continue;
            };
            if pos >= open_fence.start && pos <= open_fence.end {
                return if forward {
                    if let Some(first) = code_lines.first() {
                        first.start
                    } else {
                        self.active.buffer.next_grapheme(range.end).min(buf_len)
                    }
                } else if open_fence.start > 0 {
                    self.active.buffer.prev_grapheme(open_fence.start)
                } else {
                    fallback
                };
            }
            if let Some(cf) = close_fence
                && pos >= cf.start
                && pos <= cf.end
            {
                return if forward {
                    if cf.end < buf_len {
                        self.active.buffer.next_grapheme(cf.end)
                    } else {
                        fallback
                    }
                } else if let Some(last) = code_lines.last() {
                    last.end
                } else if open_fence.start > 0 {
                    self.active.buffer.prev_grapheme(open_fence.start)
                } else {
                    fallback
                };
            }
        }
        pos
    }

    fn prose_jump_heading(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.prose_sync_active();
        let point = self.point();
        let cur_line_start = self.active.buffer.line_range_at(point).start;
        let target = self.active.prose.as_deref().and_then(|p| {
            if forward {
                p.parsed
                    .headings
                    .iter()
                    .find(|h| h.start > cur_line_start)
                    .map(|h| (h.content_start, h.title.clone()))
            } else {
                p.parsed
                    .headings
                    .iter()
                    .rev()
                    .find(|h| h.start < cur_line_start)
                    .map(|h| (h.content_start, h.title.clone()))
            }
        });
        match target {
            Some((off, title)) => {
                self.goto(off, cx);
                self.prose_note_activity();
                self.echo(title, cx);
            }
            None => {
                self.echo(
                    if forward {
                        "No next heading"
                    } else {
                        "No previous heading"
                    },
                    cx,
                );
            }
        }
    }

    /// Visual line motion (`Up`/`Down`) through wrapped proportional lines.
    fn prose_move_visual_line(&mut self, delta: i32, cx: &mut Context<Self>) -> bool {
        let Some(geom) = self.prose_geom.get(&self.selected_pane) else {
            return false;
        };
        if geom.lines.is_empty() {
            return false;
        }
        let point = self.point();
        let Some(line_idx) = geom
            .lines
            .iter()
            .position(|l| point >= l.range.start && point <= l.range.end)
        else {
            return false;
        };
        let cur = &geom.lines[line_idx];
        let Some(caret) = cur.caret_pos(point) else {
            return false;
        };
        let target_x = caret.x;
        let lh = f32::from(cur.line_height).max(1.0);
        let cur_row = ((f32::from(caret.y - cur.origin.y)) / lh).round().max(0.0) as isize;
        let rows = cur.wrapped.row_count() as isize;
        let next_row = cur_row + delta as isize;

        let new_offset = if next_row >= 0 && next_row < rows {
            let probe = gpui::point(target_x, cur.origin.y + px((next_row as f32 + 0.5) * lh));
            cur.offset_for_point(probe)
        } else if delta > 0 {
            let Some(next) = geom.lines.get(line_idx + 1) else {
                return false;
            };
            let nlh = f32::from(next.line_height).max(1.0);
            next.offset_for_point(gpui::point(target_x, next.origin.y + px(0.5 * nlh)))
        } else {
            if line_idx == 0 {
                return false;
            }
            let prev = &geom.lines[line_idx - 1];
            let plh = f32::from(prev.line_height).max(1.0);
            let last_row = prev.wrapped.row_count().saturating_sub(1) as f32;
            prev.offset_for_point(gpui::point(
                target_x,
                prev.origin.y + px((last_row + 0.5) * plh),
            ))
        };

        self.goto(new_offset, cx);
        true
    }

    fn prose_page_scroll(&mut self, dir: f32, cx: &mut Context<Self>) {
        let Some(geom) = self.prose_geom.get(&self.selected_pane) else {
            return;
        };
        let step = (geom.viewport_height * 0.85).max(100.0);
        let max_scroll = (geom.content_height - geom.viewport_height).max(0.0);
        if let Some(p) = self.active.prose.as_deref_mut() {
            p.view.scroll_y = (p.view.scroll_y + dir * step).clamp(0.0, max_scroll);
            p.ensure_cursor_visible = false;
        }
        cx.notify();
    }

    // --- Mouse & scroll -----------------------------------------------------

    /// Map a screen coordinate inside `pane` onto a buffer byte offset.
    pub(super) fn prose_offset_at(&self, pane: usize, pos: Point<Pixels>) -> Option<usize> {
        let geom = self.prose_geom.get(&pane)?;
        if geom.lines.is_empty() {
            return Some(0);
        }
        for line in &geom.lines {
            let bottom = line.origin.y + line.total_height;
            if pos.y < bottom {
                return Some(line.offset_for_point(pos));
            }
        }
        geom.lines.last().map(|l| l.offset_for_point(pos))
    }

    /// Handle left-click in a prose pane (outline rail, frontmatter toggle,
    /// margin sidenote jump, footer pills, or prose text cursor/selection).
    pub(super) fn prose_mouse_down(
        &mut self,
        pos: Point<Pixels>,
        button: MouseButton,
        click_count: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if button != MouseButton::Left {
            return false;
        }
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        if self.pane_prose(pane).is_none() {
            return false;
        }
        if pane != self.selected_pane {
            self.select_pane(pane, cx);
        }

        // Check interactive chrome targets first (top toolbar, outline, frontmatter card, margin notes).
        let hit_target = self.prose_geom.get(&pane).and_then(|g| {
            g.targets
                .iter()
                .find(|t| match t {
                    ProseClickTarget::OutlineHeading { bounds, .. }
                    | ProseClickTarget::FrontmatterToggle { bounds }
                    | ProseClickTarget::MarginNoteJump { bounds, .. }
                    | ProseClickTarget::ToolbarCmd { bounds, .. } => bounds.contains(&pos),
                })
                .cloned()
        });

        if let Some(target) = hit_target {
            match target {
                ProseClickTarget::OutlineHeading { offset, .. }
                | ProseClickTarget::MarginNoteJump { offset, .. } => {
                    self.active.mark_active = false;
                    self.move_to(offset, cx);
                    self.prose_note_activity();
                }
                ProseClickTarget::FrontmatterToggle { .. } => {
                    self.run_prose_cmd(ProseCmd::ToggleFrontmatter, cx);
                }
                ProseClickTarget::ToolbarCmd { cmd, .. } => {
                    self.run_prose_cmd(cmd, cx);
                }
            }
            return true;
        }

        // Ignore clicks on empty whitespace inside the top toolbar band so
        // mis-clicking between buttons doesn't jump the cursor to line 1.
        if self
            .prose_geom
            .get(&pane)
            .and_then(|g| g.toolbar_bounds)
            .is_some_and(|tb| tb.contains(&pos))
        {
            return true;
        }

        let Some(offset) = self.prose_offset_at(pane, pos) else {
            return true;
        };

        if !shift
            && matches!(
                self.evil,
                EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
            )
        {
            self.evil = EvilState::Normal;
        }
        self.active.mark_active = false;

        if !shift && click_count >= 3 {
            // Triple-click in prose mode selects the whole paragraph!
            let range = self.prose_paragraph_range_at(offset);
            self.active.selected_range = range;
            self.active.selection_reversed = false;
            self.evil_sync_mouse_selection();
            cx.notify();
            return true;
        }
        if !shift && click_count == 2 {
            let wr = self.active.buffer.word_range_at(offset);
            if wr.is_empty() {
                self.move_to(offset, cx);
            } else {
                self.active.selected_range = wr;
                self.active.selection_reversed = false;
                self.evil_sync_mouse_selection();
                cx.notify();
            }
            return true;
        }

        self.prose_selecting = true;
        if shift {
            self.select_to(offset, cx);
            self.evil_sync_mouse_selection();
        } else {
            self.move_to(offset, cx);
            self.evil_clamp_cursor();
        }
        true
    }

    /// Drag-selection or toolbar-hover refresh inside a prose pane.
    pub(super) fn prose_mouse_move(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        if self.prose_selecting {
            let pane = self.selected_pane;
            if let Some(offset) = self.prose_offset_at(pane, pos) {
                self.select_to(offset, cx);
                self.evil_sync_mouse_selection();
            }
            return true;
        }
        // Trigger a crisp hover repaint when moving across the ghost toolbar band.
        if let Some(pane) = self.pane_at_position(pos)
            && let Some(tb) = self.prose_geom.get(&pane).and_then(|g| g.toolbar_bounds)
        {
            let over = tb.contains(&pos);
            if over || self.prose_hover_toolbar {
                self.prose_hover_toolbar = over;
                cx.notify();
            }
        } else if self.prose_hover_toolbar {
            self.prose_hover_toolbar = false;
            cx.notify();
        }
        false
    }

    pub(super) fn prose_mouse_up(&mut self) {
        self.prose_selecting = false;
    }

    /// Smooth pixel scroll wheel over a prose pane.
    pub(super) fn prose_scroll(
        &mut self,
        pos: Point<Pixels>,
        dy: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.pane_at_position(pos) else {
            return false;
        };
        if self.pane_prose(pane).is_none() {
            return false;
        }
        let max_scroll = self
            .prose_geom
            .get(&pane)
            .map_or(0.0, |g| (g.content_height - g.viewport_height).max(0.0));
        if let Some(p) = self.pane_prose_mut(pane) {
            p.view.scroll_y = (p.view.scroll_y - dy).clamp(0.0, max_scroll);
            p.ensure_cursor_visible = false;
            self.multiplexer_client_sync_pane_scroll(pane);
            cx.notify();
        }
        true
    }

    /// Return the paragraph byte range containing `offset` (for triple-click).
    fn prose_paragraph_range_at(&mut self, offset: usize) -> Range<usize> {
        self.prose_sync_active();
        if let Some(p) = self.active.prose.as_deref() {
            for b in &p.parsed.blocks {
                let r = b.range();
                if offset >= r.start && offset <= r.end {
                    return r;
                }
            }
        }
        self.active.buffer.line_range_at(offset)
    }
}

/// `(indent, marker_len)` for an existing list or blockquote prefix at the
/// start of `line` (allowing leading spaces for indented lists), or `(0, 0)`
/// if none.
fn block_prefix_info(line: &str) -> (usize, usize) {
    let indent = line.bytes().take_while(|&b| b == b' ').count();
    let rest = &line[indent..];
    if rest.starts_with("- [ ] ") || rest.starts_with("- [x] ") || rest.starts_with("- [X] ") {
        return (indent, 6);
    }
    if rest.starts_with("- ")
        || rest.starts_with("* ")
        || rest.starts_with("+ ")
        || (indent <= 3 && rest.starts_with("> "))
    {
        return (indent, 2);
    }
    if indent <= 3 && rest.starts_with('>') {
        return (indent, 1);
    }
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && digits <= 6
        && matches!(rest.as_bytes().get(digits), Some(b'.' | b')'))
        && rest.as_bytes().get(digits + 1) == Some(&b' ')
    {
        return (indent, digits + 2);
    }
    (0, 0)
}

/// Byte length of any line-leading concealed Markdown prefix on `line`:
/// ATX heading (`# `..`###### `), list item (`  - `, `  1. `, `  - [ ] `),
/// blockquote (`> `), or footnote definition (`[^id]: `).
fn concealed_line_prefix_len(line: &str) -> usize {
    let bytes = line.as_bytes();
    // ATX heading (up to 3 leading spaces + 1..=6 `#` + space/tab).
    let mut i = 0;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let hash_start = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    let hashes = i - hash_start;
    if hashes > 0 && hashes <= 6 && (i == bytes.len() || bytes[i] == b' ' || bytes[i] == b'\t') {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        return i;
    }
    // Footnote definition (`[^id]: `).
    if let Some(rest) = line.strip_prefix("[^")
        && let Some(close) = rest.find("]:")
        && close > 0
        && !rest[..close].contains(char::is_whitespace)
    {
        let mut pfx = 2 + close + 2;
        while pfx < bytes.len() && (bytes[pfx] == b' ' || bytes[pfx] == b'\t') {
            pfx += 1;
        }
        return pfx;
    }
    let (indent, marker_len) = block_prefix_info(line);
    if marker_len > 0 {
        indent + marker_len
    } else {
        0
    }
}

/// Whether `selected` itself is wrapped in `delim` (handling `*` / `**` / `***`
/// and `_` / `__` / `___` runs so italic doesn't strip half of a bold delimiter).
fn delim_wraps_inner(selected: &str, delim: &str) -> bool {
    if delim == "*" || delim == "**" {
        for ch in *b"*_" {
            let lead = selected.bytes().take_while(|&b| b == ch).count();
            let trail = selected.bytes().rev().take_while(|&b| b == ch).count();
            if lead + trail <= selected.len() && star_run_matches_delim(lead, trail, delim) {
                return true;
            }
        }
        return false;
    }
    selected.starts_with(delim) && selected.ends_with(delim)
}

/// Whether `line[rel_s..rel_e]` is directly enclosed by `delim` in `line`
/// (handling `*` / `**` / `***` and `_` / `__` / `___` runs cleanly).
fn delim_wraps_outside(line: &str, rel_s: usize, rel_e: usize, delim: &str) -> bool {
    let dlen = delim.len();
    if rel_s < dlen
        || rel_e + dlen > line.len()
        || !line.is_char_boundary(rel_s - dlen)
        || !line.is_char_boundary(rel_e + dlen)
    {
        return false;
    }
    if delim == "*" || delim == "**" {
        for ch in *b"*_" {
            let lead = line[..rel_s].bytes().rev().take_while(|&b| b == ch).count();
            let trail = line[rel_e..].bytes().take_while(|&b| b == ch).count();
            if star_run_matches_delim(lead, trail, delim) {
                return true;
            }
        }
        return false;
    }
    &line[rel_s - dlen..rel_s] == delim && &line[rel_e..rel_e + dlen] == delim
}

/// True when `lead`/`trail` star counts mean the text carries `delim` (`*` or `**`).
/// Pure bold (`2`) does NOT carry italic (`*`); pure italic (`1`) does NOT carry
/// bold (`**`); bold+italic (`>= 3`) carries both.
fn star_run_matches_delim(lead: usize, trail: usize, delim: &str) -> bool {
    match delim {
        "*" => (lead == 1 && trail == 1) || (lead >= 3 && trail >= 3),
        "**" => lead >= 2 && trail >= 2,
        _ => false,
    }
}

fn span_matches_delim(kind: InlineKind, delim: &str) -> bool {
    matches!(
        (kind, delim),
        (InlineKind::Bold | InlineKind::BoldItalic, "**")
            | (InlineKind::Italic | InlineKind::BoldItalic, "*")
            | (InlineKind::Strikethrough, "~~")
            | (InlineKind::Code, "`")
    )
}
