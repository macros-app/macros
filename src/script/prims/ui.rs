//! Mode line and title bar primitives.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    reg.section(Section::Ui);
    register_unary(reg, queue, "set-modeline-project", |name| {
        EditorCommand::SetModeLineSlot("project".into(), name)
    });
    register_unary(reg, queue, "set-modeline-git", |branch| {
        EditorCommand::SetModeLineSlot("git".into(), branch)
    });
    // `(set-mode-line-slot key value)` → write/clear a named mode-line register
    // (empty value clears). The general form behind project/git indicators.
    register_binary(
        reg,
        queue,
        "set-mode-line-slot",
        EditorCommand::SetModeLineSlot,
    );
    {
        // `(set-mode-line-format segs)` — replace the mode-line layout. `segs` is
        // a list of segment tokens (bare strings = literals, or `ml-field`/
        // `ml-slot`/`ml-text` tab-encoded tokens). Defined from scheme/modeline.scm.
        let q = queue.clone();
        reg.register_fn(
            "set-mode-line-format",
            move |StringList(segs): StringList| {
                q.push(EditorCommand::SetModeLineFormat(segs));
            },
        );
    }
    // `(context-menu-set-prose seq kind start end text description suggestions)` —
    // populate the open right-click context menu's spelling or grammar section.
    {
        let q = queue.clone();
        reg.register_fn(
            "context-menu-set-prose",
            move |seq: isize,
                  kind: String,
                  start: isize,
                  end: isize,
                  text: String,
                  description: String,
                  StringList(suggestions): StringList| {
                q.push(EditorCommand::ContextMenuSetProse(Box::new(
                    crate::script::ContextMenuProseArgs {
                        seq: seq.max(0) as u64,
                        kind,
                        start: start.max(0) as usize,
                        end: end.max(0) as usize,
                        text,
                        description,
                        suggestions,
                    },
                )));
            },
        );
    }
    // `(open-settings)` — open (or focus) the native Settings GUI window.
    register_nullary(reg, queue, "open-settings", EditorCommand::OpenSettings);
}
