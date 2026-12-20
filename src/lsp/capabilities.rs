//! LSP client/server capability negotiation, progress formatting, and default replies.

use serde::Deserialize;
use serde_json::{Value, json};

use super::Severity;
use super::protocol::Position;
use crate::jsonrpc::lenient;

/// The `ClientCapabilities` we advertise in `initialize`. Everything here must
/// be backed by real handling: `didSave` is sent after each successful save,
/// `workspace/applyEdit` / `workspace/configuration` requests are answered, and
/// code actions arrive as literals (resolved lazily via `codeAction/resolve`
/// when the server leaves out the edit).
pub fn client_capabilities() -> Value {
    json!({
        "workspace": {
            "applyEdit": true,
            "configuration": true,
            "symbol": {},
            "workspaceEdit": { "documentChanges": true },
            "executeCommand": {}
        },
        "textDocument": {
            "synchronization": { "didSave": true, "willSave": false, "willSaveWaitUntil": false },
            "publishDiagnostics": {},
            "completion": {
                "completionItem": {
                    "snippetSupport": false,
                    "documentationFormat": ["plaintext", "markdown"],
                    "resolveSupport": {
                        "properties": ["documentation", "detail", "additionalTextEdits"]
                    }
                }
            },
            "hover": { "contentFormat": ["plaintext", "markdown"] },
            "definition": { "linkSupport": true },
            "declaration": { "linkSupport": true },
            "typeDefinition": { "linkSupport": true },
            "implementation": { "linkSupport": true },
            "references": {},
            "documentHighlight": {},
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "formatting": {},
            "rangeFormatting": {},
            "rename": { "prepareSupport": false },
            "signatureHelp": {},
            "codeAction": {
                "codeActionLiteralSupport": {
                    "codeActionKind": {
                        "valueSet": [
                            "", "quickfix", "refactor", "refactor.extract",
                            "refactor.inline", "refactor.rewrite", "source",
                            "source.organizeImports", "source.fixAll"
                        ]
                    }
                },
                "isPreferredSupport": true,
                "dataSupport": true,
                "resolveSupport": { "properties": ["edit"] }
            },
            "semanticTokens": {
                "requests": { "full": true },
                "tokenTypes": [
                    "namespace", "type", "class", "enum", "interface",
                    "struct", "typeParameter", "parameter", "variable",
                    "property", "enumMember", "event", "function",
                    "method", "macro", "keyword", "modifier", "comment",
                    "string", "number", "regexp", "operator", "decorator"
                ],
                "tokenModifiers": [],
                "formats": ["relative"]
            }
        }
    })
}

/// JSON-RPC `MethodNotFound`, for server→client requests we don't implement.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// The reply to a server→client request that needs no editor state:
/// `Ok(result)` to answer, or `Err((code, message))` for an error response.
/// `workspace/applyEdit` is NOT handled here — it edits buffers, so the editor
/// answers it itself.
pub fn default_server_reply(method: &str, params: &Value) -> Result<Value, (i64, String)> {
    match method {
        // One `null` per requested item = "no client-side setting", which every
        // server treats as "use your defaults".
        "workspace/configuration" => {
            let n = params["items"].as_array().map_or(0, Vec::len);
            Ok(Value::Array(vec![Value::Null; n]))
        }
        // Void-result (or "no answer") requests: `null` is the correct reply.
        "window/workDoneProgress/create"
        | "client/registerCapability"
        | "client/unregisterCapability"
        | "window/showMessageRequest"
        | "workspace/workspaceFolders"
        | "workspace/semanticTokens/refresh"
        | "workspace/codeLens/refresh"
        | "workspace/inlayHint/refresh"
        | "workspace/inlineValue/refresh"
        | "workspace/diagnostic/refresh" => Ok(Value::Null),
        _ => Err((METHOD_NOT_FOUND, format!("unhandled method: {method}"))),
    }
}

/// The mode-line text for a `$/progress` begin/report `value` of a task
/// titled `title` (reports don't repeat the title), e.g.
/// `rust: Indexing 3/10 30%`.
pub fn progress_text(language: &str, title: &str, value: &Value) -> String {
    let mut text = format!("{language}: {title}");
    if let Some(message) = value["message"].as_str().filter(|m| !m.is_empty()) {
        text.push(' ');
        text.push_str(&crate::util::single_line(message));
    }
    if let Some(pct) = value["percentage"].as_u64() {
        text.push_str(&format!(" {pct}%"));
    }
    text
}

/// A diagnostic in LSP coordinates (line, UTF-16 column), before mapping to a
/// specific buffer's byte offsets.
#[derive(Clone, Debug)]
pub struct RawDiagnostic {
    pub start: Position,
    pub end: Position,
    pub severity: Severity,
    pub message: String,
    /// The diagnostic exactly as the server published it (`code`, `source`,
    /// `data`, … included), echoed back verbatim in a `codeAction` request's
    /// context so the server can match its quick fixes to it.
    pub raw: Value,
}

/// How a server wants document changes synced, from its `initialize` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SyncKind {
    /// Sync kind 0: the server wants no `didChange` notifications at all.
    None,
    /// Sync kind 1: resend the whole document on change.
    #[default]
    Full,
    /// Sync kind 2: send only the changed range.
    Incremental,
}

/// `textDocumentSync`: a bare `TextDocumentSyncKind` number or an options
/// object.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WireTextDocumentSync {
    /// Kept as a raw number: any number (even an out-of-range one) means
    /// "the pre-`save`-option form".
    Kind(serde_json::Number),
    Options {
        #[serde(default, deserialize_with = "lenient")]
        change: Option<u64>,
        #[serde(default, deserialize_with = "lenient")]
        save: Option<WireSaveOptions>,
    },
}

/// `textDocumentSync.save`: a bool or `{ includeText }`.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WireSaveOptions {
    Enabled(bool),
    #[serde(rename_all = "camelCase")]
    Options {
        #[serde(default, deserialize_with = "lenient")]
        include_text: Option<bool>,
    },
}

/// `renameProvider`: a bool or `{ prepareProvider }`.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum WireRenameProvider {
    Enabled(#[allow(dead_code)] bool),
    #[serde(rename_all = "camelCase")]
    Options {
        #[serde(default, deserialize_with = "lenient")]
        prepare_provider: Option<bool>,
    },
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCompletionProvider {
    #[serde(default, deserialize_with = "lenient")]
    trigger_characters: Option<Vec<Value>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSemanticTokensProvider {
    #[serde(default, deserialize_with = "lenient")]
    legend: Option<WireSemanticLegend>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSemanticLegend {
    #[serde(default, deserialize_with = "lenient")]
    token_types: Option<Vec<Value>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCodeActionProvider {
    #[serde(default, deserialize_with = "lenient")]
    resolve_provider: Option<bool>,
}

/// The `capabilities` of an `initialize` result — just the ones we consume.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    text_document_sync: Option<WireTextDocumentSync>,
    #[serde(default, deserialize_with = "lenient")]
    rename_provider: Option<WireRenameProvider>,
    #[serde(default, deserialize_with = "lenient")]
    completion_provider: Option<WireCompletionProvider>,
    #[serde(default, deserialize_with = "lenient")]
    semantic_tokens_provider: Option<WireSemanticTokensProvider>,
    #[serde(default, deserialize_with = "lenient")]
    code_action_provider: Option<WireCodeActionProvider>,
}

/// What a server advertised in its `initialize` result, parsed once when it
/// arrives. The `Default` (also what an empty `capabilities` parses to) is
/// what we assume until then.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ServerCapabilities {
    /// How it wants document changes synced. A missing kind defaults to full
    /// (the safe choice); an out-of-range one means no sync.
    pub sync_kind: SyncKind,
    /// Whether (and how) it wants `textDocument/didSave`: `None` = don't
    /// send, `Some(include_text)` = send. A bare-number `textDocumentSync`
    /// predates the `save` option and gets text-less notifications (matching
    /// vscode-languageclient's resolution).
    pub save: Option<bool>,
    /// `semanticTokensProvider.legend.tokenTypes`: token-type names by id.
    pub semantic_legend: Vec<String>,
    /// `renameProvider.prepareProvider`: gates the `prepareRename` pre-check.
    pub prepare_rename: bool,
    /// `completionProvider.triggerCharacters` — characters that should
    /// auto-open completion even though they aren't identifier characters
    /// (e.g. `.` for member access in OCaml/Rust).
    pub completion_triggers: Vec<String>,
    /// `codeActionProvider.resolveProvider`: edit-less code actions are
    /// completed via `codeAction/resolve` before applying.
    pub code_action_resolve: bool,
}

impl ServerCapabilities {
    /// Parse the capabilities out of an `initialize` result.
    pub fn from_initialize(result: &Value) -> Self {
        WireCapabilities::deserialize(&result["capabilities"])
            .unwrap_or_default()
            .into()
    }
}

impl From<WireCapabilities> for ServerCapabilities {
    fn from(wire: WireCapabilities) -> Self {
        let (change, save) = match wire.text_document_sync {
            Some(WireTextDocumentSync::Kind(n)) => (n.as_u64(), Some(false)),
            Some(WireTextDocumentSync::Options { change, save }) => (
                change,
                match save {
                    Some(WireSaveOptions::Enabled(true)) => Some(false),
                    Some(WireSaveOptions::Options { include_text }) => {
                        Some(include_text == Some(true))
                    }
                    Some(WireSaveOptions::Enabled(false)) | None => None,
                },
            ),
            None => (None, None),
        };
        let sync_kind = match change.unwrap_or(1) {
            1 => SyncKind::Full,
            2 => SyncKind::Incremental,
            _ => SyncKind::None,
        };
        let strings = |values: Option<Vec<Value>>| values.unwrap_or_default().into_iter();
        ServerCapabilities {
            sync_kind,
            save,
            semantic_legend: strings(
                wire.semantic_tokens_provider
                    .and_then(|p| p.legend)
                    .and_then(|l| l.token_types),
            )
            .map(|v| v.as_str().unwrap_or("").to_string())
            .collect(),
            prepare_rename: matches!(
                wire.rename_provider,
                Some(WireRenameProvider::Options {
                    prepare_provider: Some(true)
                })
            ),
            completion_triggers: strings(
                wire.completion_provider.and_then(|p| p.trigger_characters),
            )
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
            code_action_resolve: wire.code_action_provider.and_then(|p| p.resolve_provider)
                == Some(true),
        }
    }
}
