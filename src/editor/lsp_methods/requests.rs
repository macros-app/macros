//! LSP navigation, rename, symbols, and formatting requests.

use gpui::Context;
use serde_json::{Value, json};

use super::super::*;

impl Editor {
    // --- LSP navigation / rename / symbols / formatting ---------------------

    /// Send `params` for `method` to the active buffer's ready+open language
    /// server, recording `kind` so the response routes back. Returns whether it
    /// was sent (no echo — callers decide whether to report failure).
    pub(in crate::editor) fn lsp_dispatch(
        &mut self,
        method: &str,
        params: Value,
        kind: PendingRequest,
    ) -> bool {
        // The server must have every edit before it answers this request.
        self.flush_lsp_fullsync();
        let Some(language) = self.active_language() else {
            return false;
        };
        let uri = self.active_uri();
        let target = RequestTarget {
            uri: uri.clone(),
            tick: self.active.buffer.tick(),
        };
        let Some(server) = self
            .servers
            .get_mut(&language)
            .filter(|s| s.ready && s.open.contains(&uri))
        else {
            return false;
        };
        // A new semantic-tokens request for a document supersedes any still in
        // flight for it (they'd paint the same buffer, staler): cancel them.
        if matches!(kind, PendingRequest::SemanticTokens { .. }) {
            let superseded: Vec<i64> = server
                .pending
                .iter()
                .filter(|(_, (k, t))| {
                    matches!(k, PendingRequest::SemanticTokens { .. }) && t.uri == uri
                })
                .map(|(id, _)| *id)
                .collect();
            for id in superseded {
                server.pending.remove(&id);
                server.client.cancel(id);
            }
        }
        match server.client.request(method, params) {
            Some(id) => {
                server.pending.insert(id, (kind, target));
                true
            }
            None => false,
        }
    }

    /// The current edit tick of `target`'s document, or `None` once it's
    /// been killed — compared against `target.tick` to detect stale results.
    pub(super) fn target_tick(&self, target: &RequestTarget) -> Option<u64> {
        Some(match self.document_for_uri(&target.uri)? {
            None => self.active.buffer.tick(),
            Some(i) => self.inactive[i].buffer.tick(),
        })
    }

    /// Like [`lsp_dispatch`](Self::lsp_dispatch) but builds position params from
    /// point via `build` and echoes on failure. The common entry point.
    pub(in crate::editor) fn lsp_send(
        &mut self,
        method: &str,
        kind: PendingRequest,
        build: impl FnOnce(&str, usize, usize) -> Value,
        cx: &mut Context<Self>,
    ) -> bool {
        let uri = self.active_uri();
        let (line, character) = self.active.buffer.byte_to_position(self.point());
        let params = build(&uri, line, character);
        let sent = self.lsp_dispatch(method, params, kind);
        if !sent {
            self.echo(NO_LSP_FOR_BUFFER, cx);
        }
        sent
    }

    pub(in crate::editor) fn text_doc_position(uri: &str, line: usize, character: usize) -> Value {
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        })
    }

    /// `M-.` / go-to-definition (and the declaration/type/impl variants).
    pub(in crate::editor) fn lsp_goto(
        &mut self,
        method: &'static str,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.lsp_send(
            method,
            PendingRequest::Goto(what),
            Self::text_doc_position,
            cx,
        );
    }

    /// `M-?` / find references (includes the declaration).
    pub(in crate::editor) fn lsp_references(&mut self, cx: &mut Context<Self>) {
        self.lsp_send(
            "textDocument/references",
            PendingRequest::References,
            |uri, line, character| {
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character },
                    "context": { "includeDeclaration": true }
                })
            },
            cx,
        );
    }

    pub(in crate::editor) fn lsp_hover(&mut self, cx: &mut Context<Self>) {
        self.lsp_send(
            "textDocument/hover",
            PendingRequest::Hover,
            Self::text_doc_position,
            cx,
        );
    }

    pub(in crate::editor) fn lsp_signature_help(&mut self, cx: &mut Context<Self>) {
        self.lsp_send(
            "textDocument/signatureHelp",
            PendingRequest::SignatureHelp,
            Self::text_doc_position,
            cx,
        );
    }

    pub(in crate::editor) fn lsp_document_symbols(&mut self, cx: &mut Context<Self>) {
        self.lsp_send(
            "textDocument/documentSymbol",
            PendingRequest::DocumentSymbols,
            |uri, _, _| json!({ "textDocument": { "uri": uri } }),
            cx,
        );
    }

    /// `workspace/symbol` for a query read from the minibuffer.
    pub(in crate::editor) fn lsp_workspace_symbol(
        &mut self,
        query: String,
        cx: &mut Context<Self>,
    ) {
        let params = json!({ "query": query });
        if !self.lsp_dispatch("workspace/symbol", params, PendingRequest::WorkspaceSymbols) {
            self.echo(NO_LSP_FOR_BUFFER, cx);
        }
    }

    /// Rename the symbol at point to `new_name` across the workspace.
    pub(in crate::editor) fn lsp_rename(&mut self, new_name: String, cx: &mut Context<Self>) {
        self.lsp_send(
            "textDocument/rename",
            PendingRequest::Rename,
            move |uri, line, character| {
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character },
                    "newName": new_name
                })
            },
            cx,
        );
    }

    /// Format the active buffer (`textDocument/formatting`).
    pub(in crate::editor) fn lsp_format(&mut self, cx: &mut Context<Self>) {
        self.lsp_format_request(None, cx);
    }

    /// Send `textDocument/formatting` for the active buffer; `save` carries
    /// the format-on-save token. Returns whether the request went out.
    pub(in crate::editor) fn lsp_format_request(
        &mut self,
        save: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab_width = cx.global::<crate::settings::Settings>().tab_width();
        self.lsp_send(
            "textDocument/formatting",
            PendingRequest::Format { save },
            move |uri, _, _| {
                json!({
                    "textDocument": { "uri": uri },
                    "options": { "tabSize": tab_width, "insertSpaces": true }
                })
            },
            cx,
        )
    }

    /// Request code actions for byte range `start..end`, passing any
    /// overlapping diagnostics as context. Returns whether the request went out
    /// (does not echo on failure — callers decide).
    pub(in crate::editor) fn lsp_code_action_for_range(
        &mut self,
        start: usize,
        end: usize,
        kind: PendingRequest,
    ) -> bool {
        let start_pos = self.active.buffer.byte_to_position(start);
        let end_pos = self.active.buffer.byte_to_position(end);
        // The overlapping diagnostics exactly as the server published them —
        // servers match quick fixes on `code`/`source`/`data`, which a
        // re-serialized range+message would drop.
        let buffer = &self.active.buffer;
        let uri = self.active_uri();
        let context_diags: Vec<Value> = self
            .diagnostics
            .get(&uri)
            .into_iter()
            .flatten()
            .filter(|d| {
                let s = buffer.position_to_byte(d.start.line, d.start.character);
                let e = buffer.position_to_byte(d.end.line, d.end.character).max(s);
                s < end && e > start || s == start
            })
            .map(|d| d.raw.clone())
            .collect();
        let params = json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": start_pos.0, "character": start_pos.1 },
                "end": { "line": end_pos.0, "character": end_pos.1 }
            },
            "context": { "diagnostics": context_diags }
        });
        self.lsp_dispatch("textDocument/codeAction", params, kind)
    }

    /// Request code actions for the selection (or the point's line), passing any
    /// diagnostics in range as context.
    pub(in crate::editor) fn lsp_code_action(&mut self, cx: &mut Context<Self>) {
        let (start, end) = if self.active.mark_active {
            (
                self.active.selected_range.start,
                self.active.selected_range.end,
            )
        } else {
            let line = self.active.buffer.line_range_at(self.point());
            (line.start, line.end)
        };
        if !self.lsp_code_action_for_range(start, end, PendingRequest::CodeAction) {
            self.echo(NO_LSP_FOR_BUFFER, cx);
        }
    }
}
