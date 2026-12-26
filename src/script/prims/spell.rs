//! Native spell checking (scheme/spell.scm's 'native backend).

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::Spell);
    // --- Native spell checking (scheme/spell.scm's 'native backend) -------
    // `(spell-native-available?)` → #t where the OS provides a checker.
    reg.register_fn("spell-native-available?", crate::spell::available);
    {
        // `(spell-comment-text start end)` → buffer slice `[start, end)` masked
        // to syntax comments only (spaces outside comments, preserving newlines
        // and exact UTF-8 byte offsets); "" when no tree or no comments overlap.
        let shared = snapshot.clone();
        reg.register_fn(
            "spell-comment-text",
            move |a: isize, b: isize| -> String {
                let snap = shared.load();
                let Some(tree) = snap.tree.as_ref() else {
                    return String::new();
                };
                let (a, b) = (scheme_pos(a), scheme_pos(b));
                let (start, end) = (snap_byte(&snap.text, a), snap_byte(&snap.text, b));
                if start >= end {
                    return String::new();
                }
                let ranges = highlights::highlight::tree_comment_ranges(tree, start, end);
                if ranges.is_empty() {
                    return String::new();
                }
                let region = snap.text.byte_slice(start..end).to_string();
                crate::spell::mask_to_comment_ranges(&region, start, &ranges)
            },
        );
    }
    // `(spell-check-text text callback)` — callback gets "start\tend\tword"
    // rows (byte offsets into text), newline-joined; "" when nothing is wrong.
    register_binary(
        reg,
        queue,
        "spell-check-text",
        |text, Callback(callback)| EditorCommand::SpellCheck { text, callback },
    );
    // `(spell-suggest word callback)` — callback gets one suggestion per line.
    register_binary(
        reg,
        queue,
        "spell-suggest",
        |word, Callback(callback)| EditorCommand::SpellSuggest { word, callback },
    );
    register_unary(
        reg,
        queue,
        "spell-learn-word",
        EditorCommand::SpellLearnWord,
    );
}
