//! Tree-sitter primitives: synchronous syntax-tree reads over the published
//! snapshot, and async queries.

use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::TreeSitter);
    // `(buffer-language)` → the highlighting language ("" when none).
    register_snapshot_read(reg, snapshot, "buffer-language", |s| s.language.clone());
    {
        // `(ts-ancestors pos)` → flat `(kind start end …)` of every syntax node
        // containing pos, innermost first; `()` without a tree. Synchronous —
        // the published snapshot carries the tree.
        let shared = snapshot.clone();
        reg.register_fn(
            "ts-ancestors",
            move |NonNeg(pos): NonNeg| -> Vec<SchemeValue> {
                let snap = shared.load();
                let Some(tree) = snap.tree.as_ref() else {
                    return Vec::new();
                };
                highlights::highlight::tree_ancestors(tree, pos)
                    .into_iter()
                    .flat_map(|(k, s, e)| {
                        [
                            SchemeValue::String(k),
                            SchemeValue::Int(s as i64),
                            SchemeValue::Int(e as i64),
                        ]
                    })
                    .collect()
            },
        );
    }
    {
        // `(ts-children start end)` → flat `(kind start end named? …)` of the
        // children of the node spanning exactly [start, end).
        let shared = snapshot.clone();
        reg.register_fn(
            "ts-children",
            move |NonNeg(start): NonNeg, NonNeg(end): NonNeg| -> Vec<SchemeValue> {
                let snap = shared.load();
                let Some(tree) = snap.tree.as_ref() else {
                    return Vec::new();
                };
                highlights::highlight::tree_children(tree, start, end)
                    .into_iter()
                    .flat_map(|(k, s, e, named)| {
                        [
                            SchemeValue::String(k),
                            SchemeValue::Int(s as i64),
                            SchemeValue::Int(e as i64),
                            SchemeValue::Bool(named),
                        ]
                    })
                    .collect()
            },
        );
    }
    {
        // `(ts-ranges-of-kinds '("function_item" …))` → flat `(start end …)` of
        // every node of those kinds, in document order.
        let shared = snapshot.clone();
        reg.register_fn(
            "ts-ranges-of-kinds",
            move |StringList(kinds): StringList| -> Vec<usize> {
                let snap = shared.load();
                let Some(tree) = snap.tree.as_ref() else {
                    return Vec::new();
                };
                highlights::highlight::tree_ranges_of_kinds(tree, &kinds)
                    .into_iter()
                    .flat_map(|(s, e)| [s, e])
                    .collect()
            },
        );
    }
    {
        // `(ts-comment-ranges start end)` → flat `(start end …)` byte ranges of
        // every syntax comment overlapping `[start, end)`, clamped to `[start, end]`,
        // in document order; `()` without a syntax tree.
        let shared = snapshot.clone();
        reg.register_fn(
            "ts-comment-ranges",
            move |NonNeg(start): NonNeg, NonNeg(end): NonNeg| -> Vec<usize> {
                let snap = shared.load();
                let Some(tree) = snap.tree.as_ref() else {
                    return Vec::new();
                };
                highlights::highlight::tree_comment_ranges(tree, start, end)
                    .into_iter()
                    .flat_map(|(s, e)| [s, e])
                    .collect()
            },
        );
    }
    register_binary(
        reg,
        queue,
        "tree-sitter-query",
        |query, callback: Callback| EditorCommand::TreeSitterQuery {
            query,
            callback: callback.0,
        },
    );
}
