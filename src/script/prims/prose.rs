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
    register_snapshot_read(reg, snapshot, "prose-buffer?", |s| s.prose.is_some());
    register_snapshot_read(reg, snapshot, "prose-word-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.words)
    });
    register_snapshot_read(reg, snapshot, "prose-char-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.chars)
    });
    register_snapshot_read(reg, snapshot, "prose-sentence-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.sentences)
    });
    register_snapshot_read(reg, snapshot, "prose-paragraph-count", |s| {
        s.prose.as_ref().map_or(0, |p| p.paragraphs)
    });
    register_snapshot_read(reg, snapshot, "prose-reading-minutes", |s| {
        s.prose.as_ref().map_or(0, |p| p.reading_minutes)
    });
    register_snapshot_read(reg, snapshot, "prose-word-goal", |s| {
        s.prose.as_ref().map_or(0, |p| p.word_goal)
    });
    register_snapshot_read(reg, snapshot, "prose-focus-mode", |s| {
        s.prose
            .as_ref()
            .map_or_else(|| "off".to_string(), |p| p.focus.clone())
    });
    register_snapshot_read(reg, snapshot, "prose-lens", |s| {
        s.prose
            .as_ref()
            .map_or_else(|| "off".to_string(), |p| p.lens.clone())
    });
    register_snapshot_read(reg, snapshot, "prose-typewriter?", |s| {
        s.prose.as_ref().is_some_and(|p| p.typewriter)
    });
    register_snapshot_read(reg, snapshot, "prose-outline?", |s| {
        s.prose.as_ref().is_some_and(|p| p.outline)
    });
    register_snapshot_read(reg, snapshot, "prose-margin-notes?", |s| {
        s.prose.as_ref().is_some_and(|p| p.margin_notes)
    });
    register_snapshot_read(reg, snapshot, "prose-toolbar?", |s| {
        s.prose.as_ref().is_some_and(|p| p.toolbar)
    });
    register_snapshot_read(reg, snapshot, "prose-book-indent?", |s| {
        s.prose.as_ref().is_some_and(|p| p.book_indent)
    });
    register_snapshot_read(reg, snapshot, "prose-font-size", |s| {
        s.prose.as_ref().map_or(0.0, |p| p.font_size as f64)
    });
    register_snapshot_read(reg, snapshot, "prose-column-width", |s| {
        s.prose.as_ref().map_or(0.0, |p| p.column_width as f64)
    });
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

    register_unary(reg, queue, "prose-set-font", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetFont(s))
    });
    register_unary(reg, queue, "prose-set-font-size", |n: f64| {
        EditorCommand::ProseOp(ProseOp::SetFontSize(n as f32))
    });
    register_unary(reg, queue, "prose-set-column-width", |n: f64| {
        EditorCommand::ProseOp(ProseOp::SetColumnWidth(n as f32))
    });
    register_unary(reg, queue, "prose-set-focus", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetFocus(s))
    });
    register_unary(reg, queue, "prose-set-lens", |s: String| {
        EditorCommand::ProseOp(ProseOp::SetLens(s))
    });
    register_unary(reg, queue, "prose-set-word-goal", |n: usize| {
        EditorCommand::ProseOp(ProseOp::SetWordGoal(n))
    });
    register_unary(reg, queue, "prose-goto-heading", |idx: usize| {
        EditorCommand::ProseOp(ProseOp::GotoHeading(idx))
    });
    register_unary(reg, queue, "prose-insert-image-file", |path: String| {
        EditorCommand::ProseOp(ProseOp::InsertImage(path))
    });
    register_unary(reg, queue, "prose-find-file", EditorCommand::ProseFindFile);
    register_binary(reg, queue, "prose-open-buffer", |name, text| {
        EditorCommand::ProseOp(ProseOp::OpenBuffer { name, text })
    });
}
