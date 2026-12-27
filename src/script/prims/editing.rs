//! Primitives that mutate the current buffer: insertion, goto, regions and
//! selections, the clipboard, snippets and undo grouping.

use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    reg.section(Section::Editing);
    // Commands carrying a payload.
    register_unary(reg, queue, "insert", EditorCommand::Insert);
    register_unary(reg, queue, "clipboard-set", EditorCommand::ClipboardSet);
    // `(reindent-lines first last)` — Vim `=` over 0-based lines.
    register_binary(reg, queue, "reindent-lines", EditorCommand::ReindentLines);
    // `(lisp-indent-rule "name" "spec")` — how Lisp forms headed by `name`
    // indent (Emacs `lisp-indent-function`): "body" (definer: body one step),
    // "function" (align under the first argument), "clauses" (cond-style), or
    // a count like "1" of distinguished arguments before the body.
    register_binary(
        reg,
        queue,
        "lisp-indent-rule",
        |name: String, spec: String| EditorCommand::SetLispIndent { name, spec },
    );
    register_unary(reg, queue, "snippet-expand", EditorCommand::SnippetExpand);
    register_unary(reg, queue, "goto-char", |Pos(n)| EditorCommand::GotoChar(n));
    register_binary(reg, queue, "delete-region", |Pos(start), Pos(end)| {
        EditorCommand::DeleteRegion { start, end }
    });
    register_binary(
        reg,
        queue,
        "kill-region-between",
        |Pos(start), Pos(end)| EditorCommand::KillRegionBetween { start, end },
    );
    // `(buffer-narrow start end)`: restrict the buffer to `[start, end)` — the
    // primitive behind `narrow-to-region` (scheme/narrow.scm). `widen` undoes it.
    register_binary(reg, queue, "buffer-narrow", |Pos(start), Pos(end)| {
        EditorCommand::NarrowToRegion { start, end }
    });
    register_binary(reg, queue, "set-region", |Pos(start), Pos(end)| {
        EditorCommand::SetRegion { start, end }
    });
    {
        // `(set-selections '(a0 h0 a1 h1 …))` — replace the whole selection set
        // from a flat list of alternating anchor/head byte offsets (the first
        // pair is the primary). The Scheme reader returns selections in the same
        // flat shape (see the `selections` read), so a motion is read → map →
        // set-selections. An odd trailing element is ignored.
        let q = queue.clone();
        reg.register_fn("set-selections", move |flat: SchemeValue| {
            let v = steel_usize_list(&flat);
            let pairs = v.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])).collect();
            q.push(EditorCommand::SetSelections(pairs));
        });
    }
    register_ternary(
        reg,
        queue,
        "replace-region",
        |Pos(start), Pos(end), text| EditorCommand::ReplaceRegion { start, end, text },
    );
    register_binary(reg, queue, "insert-at", |Pos(pos), text| {
        EditorCommand::InsertAt { pos, text }
    });
    register_nullary(reg, queue, "undo-boundary", EditorCommand::UndoBoundary);
    // `(undo-amalgamate-begin)` … `(undo-amalgamate-end)` — fold every edit
    // made between them, across any number of commands, into ONE undo step.
    register_nullary(
        reg,
        queue,
        "undo-amalgamate-begin",
        EditorCommand::UndoAmalgamateBegin,
    );
    register_nullary(
        reg,
        queue,
        "undo-amalgamate-end",
        EditorCommand::UndoAmalgamateEnd,
    );
    register_unary(reg, queue, "undo-tree-dump", |Callback(cb)| {
        EditorCommand::UndoTreeDump(cb)
    });
    register_binary(reg, queue, "append-to-buffer", |name, text| {
        EditorCommand::AppendToBuffer { name, text }
    });
}
