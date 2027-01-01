//! ANVIL REPL primitives: a second, independent Steel interpreter.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    reg.section(Section::Anvil);
    // --- ANVIL REPL (a second, independent Steel interpreter) -------------
    {
        // `(anvil-eval source on-result)` evaluates `source` in the separate
        // REPL image; the printed result is delivered to the Scheme function
        // named `on-result` (in this engine) as a single string argument.
        register_binary(reg, queue, "anvil-eval", |source, Callback(on_result)| {
            EditorCommand::Anvil(AnvilCmd::Eval { source, on_result })
        });
    }
    {
        // `(anvil-interrupt)` cancels the REPL's current evaluation;
        // `(anvil-reset)` rebuilds the REPL image from scratch.
        register_nullary(
            reg,
            queue,
            "anvil-interrupt",
            EditorCommand::Anvil(AnvilCmd::Interrupt),
        );
        register_nullary(
            reg,
            queue,
            "anvil-reset",
            EditorCommand::Anvil(AnvilCmd::Reset),
        );
        // The REPL buffer itself: open it, RET, and input history (the buffer's
        // input region is tracked in Rust — see editor/anvil_repl.rs).
        register_nullary(
            reg,
            queue,
            "anvil-repl-open",
            EditorCommand::Anvil(AnvilCmd::ReplOpen),
        );
        register_nullary(
            reg,
            queue,
            "anvil-send-input",
            EditorCommand::Anvil(AnvilCmd::SendInput),
        );
        register_nullary(
            reg,
            queue,
            "anvil-history-previous",
            EditorCommand::Anvil(AnvilCmd::History(true)),
        );
        register_nullary(
            reg,
            queue,
            "anvil-history-next",
            EditorCommand::Anvil(AnvilCmd::History(false)),
        );
        // SLIME-style interaction commands. The editor computes the buffer
        // context (the form at point, the symbol at point, the file path) since
        // that needs the live buffer; the result streams back to the REPL.
        register_nullary(
            reg,
            queue,
            "anvil-eval-defun",
            EditorCommand::Anvil(AnvilCmd::EvalDefun),
        );
        register_nullary(
            reg,
            queue,
            "anvil-load-file",
            EditorCommand::Anvil(AnvilCmd::LoadFile),
        );
        register_nullary(
            reg,
            queue,
            "anvil-test-file",
            EditorCommand::Anvil(AnvilCmd::TestFile),
        );
        register_nullary(
            reg,
            queue,
            "anvil-eval-last-sexp",
            EditorCommand::Anvil(AnvilCmd::EvalLastSexp),
        );
        register_nullary(reg, queue, "anvil-doc", EditorCommand::Anvil(AnvilCmd::Doc));
        register_nullary(
            reg,
            queue,
            "anvil-macroexpand",
            EditorCommand::Anvil(AnvilCmd::Macroexpand),
        );
        register_unary(reg, queue, "anvil-apropos", |p| {
            EditorCommand::Anvil(AnvilCmd::Apropos(p))
        });
        register_nullary(
            reg,
            queue,
            "anvil-signature",
            EditorCommand::Anvil(AnvilCmd::Signature),
        );
    }
}
