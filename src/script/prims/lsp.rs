//! Language-server primitives: server configuration, requests, edits and
//! diagnostics.

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::Lsp);
    {
        // Captures the `with-process-env` overrides now: the server is spawned
        // later, on the editor thread, outside this extent.
        let q = queue.clone();
        reg.register_fn("set-lsp", move |language: String, command: String| {
            q.push(EditorCommand::Lsp(LspCmd::SetServer(
                language,
                command,
                crate::process::current(),
            )));
        });
    }
    register_unary(reg, queue, "lsp-rename-to", |n| {
        EditorCommand::Lsp(LspCmd::Rename(n))
    });
    register_unary(reg, queue, "lsp-workspace-symbol-go", |q| {
        EditorCommand::Lsp(LspCmd::WorkspaceSymbol(q))
    });
    {
        let q = queue.clone();
        // (lsp-request method kind params callback) — the generic bridge.
        reg.register_fn(
            "lsp-request",
            move |method: String, kind: String, params: String, callback: Callback| {
                let callback = callback.0;
                q.push(EditorCommand::Lsp(LspCmd::Request {
                    method,
                    kind: crate::lsp::ParamsKind::parse(&kind),
                    params,
                    callback,
                }));
            },
        );
    }
    register_ternary(reg, queue, "lsp-goto", |uri, line, character| {
        EditorCommand::Lsp(LspCmd::Goto {
            uri,
            line,
            character,
        })
    });
    register_unary(reg, queue, "lsp-apply-workspace-edit", |j| {
        EditorCommand::Lsp(LspCmd::ApplyWorkspaceEdit(j))
    });
    register_unary(reg, queue, "lsp-apply-text-edits", |j| {
        EditorCommand::Lsp(LspCmd::ApplyTextEdits(j))
    });
    register_binary(reg, queue, "set-lsp-format-on-save", |l, on| {
        EditorCommand::Lsp(LspCmd::SetFormatOnSave(l, on))
    });
    // `(set-lsp-init-options language json)` — JSON object string sent as
    // `initializationOptions` in the server's `initialize` request (`""` clears).
    register_binary(reg, queue, "set-lsp-init-options", |l, j| {
        EditorCommand::Lsp(LspCmd::SetInitOptions(l, j))
    });
    // `(set-lsp-settings language json)` — JSON object string pushed via
    // `workspace/didChangeConfiguration` and returned to `workspace/configuration`
    // requests (`""` clears).
    register_binary(reg, queue, "set-lsp-settings", |l, j| {
        EditorCommand::Lsp(LspCmd::SetSettings(l, j))
    });
    register_unary(reg, queue, "lsp-semantic-tokens", |Callback(cb)| {
        EditorCommand::Lsp(LspCmd::SemanticTokens(cb))
    });
    register_unary(reg, queue, "lsp-semantic-tokens-range", |Callback(cb)| {
        EditorCommand::Lsp(LspCmd::SemanticTokensRange(cb))
    });
    register_unary(reg, queue, "lsp-semantic-tokens-delta", |Callback(cb)| {
        EditorCommand::Lsp(LspCmd::SemanticTokensDelta(cb))
    });
    // `(diagnostics)` → the active buffer's LSP diagnostics, each a record
    // "line\tcol\tseverity\tmessage" (line/col 0-based). The library splits it.
    register_snapshot_read(reg, snapshot, "diagnostics", |s| s.diagnostics.clone());
}
