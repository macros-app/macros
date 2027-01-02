//! The prose / writer buffer primitives (see `scheme/prose.scm` for the
//! overview): reads from the published [`ProseSnapshot`](crate::script::ProseSnapshot)
//! and queued [`ProseOp`](crate::prose::cmd::ProseOp)s.

use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    use crate::prose::cmd::ProseOp;
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::Prose);
    // `(prose-buffer?)` → #t when the active buffer is open in Prose / Writer mode.
    register_snapshot_read(reg, snapshot, "prose-buffer?", |s| s.prose.is_some());
    // `(prose-word-count)` → word count of the active prose buffer (0 outside prose mode).
    register_snapshot_read(reg, snapshot, "prose-word-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.words)
    });
    // `(prose-char-count)` → character count of the active prose buffer.
    register_snapshot_read(reg, snapshot, "prose-char-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.chars)
    });
    // `(prose-sentence-count)` → sentence count of the active prose buffer.
    register_snapshot_read(reg, snapshot, "prose-sentence-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.sentences)
    });
    // `(prose-paragraph-count)` → paragraph count of the active prose buffer.
    register_snapshot_read(reg, snapshot, "prose-paragraph-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.paragraphs)
    });
    // `(prose-reading-minutes)` → estimated reading time in minutes.
    register_snapshot_read(reg, snapshot, "prose-reading-minutes", |s| {
        s.prose.as_ref().map_or(0, |p| p.reading_minutes)
    });
    // `(prose-word-goal)` → configured word-count target (0 when unset).
    register_snapshot_read(reg, snapshot, "prose-word-goal", |s| {
        s.prose.as_ref().map_or(0, |p| p.word_goal)
    });
    // `(prose-focus-mode)` → active focus mode: `"off"`, `"sentence"`, or `"paragraph"`.
    register_snapshot_read(reg, snapshot, "prose-focus-mode", |s| {
        s.prose
            .as_ref()
            .map_or_else(|| "off".to_string(), |p| p.focus.clone())
    });
    // `(prose-lens)` → active craft lens: `"off"`, `"dialogue"`, `"rhythm"`, or `"echo"`.
    register_snapshot_read(reg, snapshot, "prose-lens", |s| {
        s.prose
            .as_ref()
            .map_or_else(|| "off".to_string(), |p| p.lens.clone())
    });
    // `(prose-typewriter?)` → #t when typewriter vertical centering is enabled.
    register_snapshot_read(reg, snapshot, "prose-typewriter?", |s| {
        s.prose.as_ref().is_some_and(|p| p.typewriter)
    });
    // `(prose-outline?)` → #t when the document outline sidebar is visible.
    register_snapshot_read(reg, snapshot, "prose-outline?", |s| {
        s.prose.as_ref().is_some_and(|p| p.outline)
    });
    // `(prose-margin-notes?)` → #t when margin footnote/comment cards are visible.
    register_snapshot_read(reg, snapshot, "prose-margin-notes?", |s| {
        s.prose.as_ref().is_some_and(|p| p.margin_notes)
    });
    // `(prose-toolbar?)` → #t when the prose formatting toolbar is visible.
    register_snapshot_read(reg, snapshot, "prose-toolbar?", |s| {
        s.prose.as_ref().is_some_and(|p| p.toolbar)
    });
    // `(prose-book-indent?)` → #t when first-line book paragraph indentation is enabled.
    register_snapshot_read(reg, snapshot, "prose-book-indent?", |s| {
        s.prose.as_ref().is_some_and(|p| p.book_indent)
    });
    // `(prose-font-size)` → effective prose body font size in pixels.
    register_snapshot_read(reg, snapshot, "prose-font-size", |s| {
        s.prose.as_ref().map_or(0.0, |p| p.font_size as f64)
    });
    // `(prose-column-width)` → prose reading column width in pixels (420–1200).
    register_snapshot_read(reg, snapshot, "prose-column-width", |s| {
        s.prose.as_ref().map_or(0.0, |p| p.column_width as f64)
    });
    // `(prose-headings)` → list of `(level title byte-offset section-words)` entries.
    register_snapshot_read(reg, snapshot, "prose-headings", |s| {
        s.prose.as_ref().map_or_else(Vec::new, |p| {
            p.headings
                .iter()
                .map(|(lvl, title, start, words)| {
                    SchemeValue::List(vec![
                        SchemeValue::Int(*lvl as i64),
                        SchemeValue::String(title.clone()),
                        SchemeValue::Int(*start as i64),
                        SchemeValue::Int(*words as i64),
                    ])
                })
                .collect()
        })
    });

    // `(prose-set-font family)` — set the prose body font family (`""` resets to default).
    register_unary(reg, queue, "prose-set-font", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetFont(s))
    });
    // `(prose-set-font-size px)` — set the prose body font size in pixels (clamped 8–48; `<= 0` resets).
    register_unary(reg, queue, "prose-set-font-size", |n: f64| {
        EditorCommand::ProseOp(ProseOp::SetFontSize(n as f32))
    });
    // `(prose-set-column-width px)` — set the prose column width in pixels (clamped 420–1200).
    register_unary(reg, queue, "prose-set-column-width", |n: f64| {
        EditorCommand::ProseOp(ProseOp::SetColumnWidth(n as f32))
    });
    // `(prose-set-focus mode)` — set focus dimming: `"off"`, `"sentence"`, or `"paragraph"`.
    register_unary(reg, queue, "prose-set-focus", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetFocus(s))
    });
    // `(prose-set-lens lens)` — set craft lens: `"off"`, `"dialogue"`, `"rhythm"`, or `"echo"`.
    register_unary(reg, queue, "prose-set-lens", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetLens(s))
    });
    // `(prose-set-word-goal count)` — set word-count goal (`0` clears the goal).
    register_unary(reg, queue, "prose-set-word-goal", |n: usize| {
        EditorCommand::ProseOp(ProseOp::SetWordGoal(n))
    });
    // `(prose-set-book-indent enabled)` — explicitly enable or disable book-style paragraph indents.
    register_unary(reg, queue, "prose-set-book-indent", |enabled: bool| {
        EditorCommand::ProseOp(ProseOp::SetBookIndent(enabled))
    });
    // `(prose-goto-heading index)` — jump to the 0-based heading in `(prose-headings)`.
    register_unary(reg, queue, "prose-goto-heading", |idx: usize| {
        EditorCommand::ProseOp(ProseOp::GotoHeading(idx))
    });
    // `(prose-insert-image-file path)` — insert an inline Markdown image reference for `path`.
    register_unary(reg, queue, "prose-insert-image-file", |path: String| {
        EditorCommand::ProseOp(ProseOp::InsertImage(path))
    });
    // `(prose-find-file path)` — open `path` directly in Prose / Writer mode.
    register_unary(reg, queue, "prose-find-file", EditorCommand::ProseFindFile);
    // `(prose-open-buffer name text)` — open an in-memory Prose buffer with initial Markdown `text`.
    register_binary(reg, queue, "prose-open-buffer", |name, text| {
        EditorCommand::ProseOp(ProseOp::OpenBuffer { name, text })
    });
}
