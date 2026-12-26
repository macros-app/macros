use std::io::BufReader;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::Sender;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

use crate::jsonrpc;
use crate::process::{EnvOverrides, ProcessGroup};
use crate::transport;

mod builtin;
mod capabilities;
mod protocol;
mod uri;

pub use builtin::SteelLsp;
#[cfg(test)]
pub use capabilities::METHOD_NOT_FOUND;
pub use capabilities::{
    RawDiagnostic, ServerCapabilities, SyncKind, client_capabilities, default_server_reply,
    progress_text, resolve_workspace_configuration,
};
#[cfg(test)]
pub use protocol::PrepareRename;
pub use protocol::{
    CallDirection, CodeAction, CompletionItem, Location, Position, SymbolInfo, TextEdit,
    WorkspaceEdit, apply_edits_to_text, apply_semantic_delta, decode_semantic_data,
    merge_resolved_completion, parse_call_hierarchy, parse_code_actions, parse_code_lens_title,
    parse_code_lenses, parse_completion, parse_diagnostics, parse_hover, parse_locations,
    parse_prepare_rename, parse_signature_help, parse_symbols, parse_text_edits,
    parse_workspace_edit, semantic_data, semantic_result_id, symbol_kind_name,
};
#[cfg(test)]
pub use uri::normalize_uri;
pub use uri::{path_to_uri, uri_to_path};

/// An LSP diagnostic severity. Declared worst-first so the derived `Ord`
/// makes "worst severity" an explicit `min()` (matching the wire encoding,
/// where 1 = error is the smallest value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Severity {
    Error = 1,
    Warning = 2,
    Info = 3,
    Hint = 4,
}

impl Severity {
    /// From the wire integer (1–4). Anything else — including a missing field —
    /// is treated as an error, matching the old `unwrap_or(1)` default.
    pub fn from_wire(n: u64) -> Self {
        match n {
            2 => Severity::Warning,
            3 => Severity::Info,
            4 => Severity::Hint,
            _ => Severity::Error,
        }
    }

    /// The lowercase name Scheme sees (`error`, `warning`, `info`, `hint`).
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
            Severity::Hint => "hint",
        }
    }
}

/// A diagnostic from the language server, already mapped to buffer byte offsets.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub severity: Severity,
    pub message: String,
}

/// How `(lsp-request method kind params callback)` builds a request's base
/// params around the active buffer (its `kind` argument).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamsKind {
    /// `textDocument` + `position` (point) — also any unrecognized kind.
    Position,
    /// `textDocument` alone.
    Document,
    /// `textDocument` + the whole document as `range`.
    Range,
    /// `textDocument` + the region (or point's line) as `range`, plus
    /// formatting `options`.
    Region,
    /// `textDocument` + `positions: [point]`.
    Positions,
    /// No base: the caller's params verbatim.
    Raw,
}

impl ParamsKind {
    /// Parse the Scheme-side kind name.
    pub fn parse(kind: &str) -> Self {
        match kind {
            "document" => ParamsKind::Document,
            "range" => ParamsKind::Range,
            "region" => ParamsKind::Region,
            "positions" => ParamsKind::Positions,
            "raw" => ParamsKind::Raw,
            _ => ParamsKind::Position,
        }
    }
}

/// A minimal LSP client: one server process, JSON-RPC over stdio. A background
/// thread reads framed messages and forwards them as JSON `Value`s over a
/// channel; the editor drives requests/notifications from the main thread.
pub struct LspClient {
    /// The server's process group; killed and reaped on Drop (an `Option`
    /// only so Drop can move it to a reaper thread).
    child: Option<ProcessGroup>,
    /// Outgoing framed messages, drained by a writer thread so the UI never
    /// blocks on a full stdin pipe (e.g. a large `didOpen` to a busy server).
    outgoing: Sender<String>,
    next_id: i64,
    root_uri: String,
    init_options: Option<Value>,
}

impl LspClient {
    /// Spawn `command` rooted at `root` with `env` applied, returning the
    /// client and a receiver of incoming messages. `Err(reason)` if the
    /// process can't start — the reason is human-readable and, for a missing
    /// executable, names the program and the `PATH` it was searched in (the
    /// usual GUI-launch failure mode).
    #[cfg(test)]
    pub fn start(
        command: &str,
        root: &Path,
        env: &EnvOverrides,
    ) -> Result<(Self, UnboundedReceiver<Value>), String> {
        Self::start_with_options(command, root, env, None)
    }

    /// Spawn `command` rooted at `root` with `env` and optional LSP
    /// `initializationOptions` included in the `initialize` request.
    pub fn start_with_options(
        command: &str,
        root: &Path,
        env: &EnvOverrides,
        init_options: Option<Value>,
    ) -> Result<(Self, UnboundedReceiver<Value>), String> {
        // The command may include quoted paths with spaces and arguments,
        // e.g. `"/opt/my lsp/server" --stdio`.
        let mut parts = crate::lsp_catalog::split_command(command).into_iter();
        let program = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "empty LSP command".to_string())?;
        // `Command::new` does no shell expansion, so expand a leading `~/` in the
        // program path ourselves — otherwise `~/.opam/…/ocaml_lsp` is looked up
        // as a literal path and fails with NotFound.
        let program = crate::util::expand_tilde(&program);
        // Its own process group, so dropping the client takes down whatever a
        // wrapper (`npx`, `sh -c`, `opam exec`) spawned too, not just the
        // wrapper (mirrors `make-process` and DAP adapters).
        let transport::StdioTransport {
            group,
            stdin,
            stdout,
            stderr,
        } = transport::spawn_stdio(&program, parts, root, env).map_err(|e| e.to_string())?;

        // Reader thread: framed messages → channel the editor drains async.
        let (tx, rx) = unbounded();
        // Forward the server's stderr as synthetic `$/stderr` notifications on the
        // same channel, so the editor can surface it in `*lsp-log*` (otherwise a
        // crash/startup failure is invisible).
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            transport::for_each_stderr_line(stderr, |line| {
                let msg = json!({ "method": "$/stderr", "params": { "line": line } });
                tx_err.unbounded_send(msg).is_ok()
            });
        });
        std::thread::spawn(move || read_loop(stdout, tx));

        let mut client = Self {
            child: Some(group),
            outgoing: transport::spawn_writer(stdin),
            next_id: 1,
            root_uri: path_to_uri(root),
            init_options,
        };
        client.send_initialize();
        Ok((client, rx))
    }

    fn send(&mut self, message: &Value) {
        // Non-blocking: hand the framed message to the writer thread. If the
        // channel is gone the server has died; the editor drops the client.
        let _ = self.outgoing.send(transport::frame(&message.to_string()));
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&jsonrpc::notification(method, params));
    }

    fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&jsonrpc::request(id, method, params));
        id
    }

    fn send_initialize(&mut self) {
        let root = self.root_uri.clone();
        let mut params = json!({
            "processId": std::process::id(),
            "rootUri": root,
            "capabilities": client_capabilities(),
        });
        if let Some(opts) = &self.init_options {
            params["initializationOptions"] = opts.clone();
        }
        self.send_request("initialize", params);
    }
}

impl LanguageServer for LspClient {
    /// Acknowledge the server's `initialize` response.
    fn initialized(&mut self) {
        self.notify("initialized", json!({}));
    }

    fn did_change_configuration(&mut self, settings: Value) {
        self.notify(
            "workspace/didChangeConfiguration",
            json!({ "settings": settings }),
        );
    }

    /// The spec's polite exit: servers flush caches and stop their own
    /// children (rust-analyzer's proc-macro server, tsserver, …) on `exit`,
    /// which a group SIGKILL can't do for anything that left the group.
    /// The response to `shutdown` isn't awaited — servers process requests in
    /// order, and the caller's grace period covers both.
    fn begin_shutdown(&mut self) -> Option<ProcessGroup> {
        let group = self.child.take()?;
        self.send_request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        Some(group)
    }

    fn did_open(&mut self, uri: &str, language_id: &str, version: i32, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": version,
                    "text": text,
                }
            }),
        );
    }

    /// Full-document sync (used when the server only supports `Full`).
    fn did_change(&mut self, uri: &str, version: i32, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [ { "text": text } ]
            }),
        );
    }

    /// Incremental sync: one ranged change. `start`/`end` are pre-edit LSP
    /// positions; `text` is the replacement.
    fn did_change_incremental(
        &mut self,
        uri: &str,
        version: i32,
        start: Position,
        end: Position,
        text: &str,
    ) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [ {
                    "range": {
                        "start": { "line": start.line, "character": start.character },
                        "end": { "line": end.line, "character": end.character },
                    },
                    "text": text,
                } ]
            }),
        );
    }

    /// Request completions at a position; returns the request id to match the
    /// response.
    fn completion(&mut self, uri: &str, line: usize, character: usize) -> i64 {
        self.send_request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        )
    }

    /// Send an arbitrary request, returning its id (the generic path the editor
    /// uses for navigation/rename/symbols/etc.).
    fn request(&mut self, method: &str, params: Value) -> Option<i64> {
        Some(self.send_request(method, params))
    }

    /// Reply to a server→client request with `result`.
    fn respond(&mut self, id: Value, result: Value) {
        self.send(&jsonrpc::response(id, result));
    }

    /// Reply to a server→client request with a JSON-RPC error.
    fn respond_error(&mut self, id: Value, code: i64, message: &str) {
        self.send(&jsonrpc::error_response(id, code, message));
    }

    fn did_close(&mut self, uri: &str) {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    /// `textDocument/didSave`; `text` is included only when the server asked.
    fn did_save(&mut self, uri: &str, text: Option<&str>) {
        let mut params = json!({ "textDocument": { "uri": uri } });
        if let Some(text) = text {
            params["text"] = json!(text);
        }
        self.notify("textDocument/didSave", params);
    }

    /// `$/cancelRequest` for an in-flight request we no longer want.
    fn cancel(&mut self, id: i64) {
        self.notify("$/cancelRequest", json!({ "id": id }));
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if let Some(mut group) = self.child.take() {
            // Kill the whole group (see `start`), then reap it, or it lingers
            // as a zombie. SIGKILL makes the reap prompt, but do it off-thread
            // so a drop on the UI thread never blocks.
            group.kill_now();
            std::thread::spawn(move || drop(group));
        }
    }
}

/// A language-server backend: an external process ([`LspClient`]) or the
/// in-process [`SteelLsp`]. The editor drives both through this trait, so
/// nothing downstream of here cares which kind it's talking to. Requests
/// return the id their response will carry; a backend that has no use for a
/// notification keeps the default no-op.
pub trait LanguageServer {
    /// Acknowledge the server's `initialize` response.
    fn initialized(&mut self) {}

    /// Push updated workspace settings (`workspace/didChangeConfiguration`).
    fn did_change_configuration(&mut self, _settings: Value) {}

    /// Ask the server to exit (`shutdown` + `exit`) and hand back its process
    /// group for the caller to reap with a grace period. `None` for an
    /// in-process backend, or once already called.
    fn begin_shutdown(&mut self) -> Option<ProcessGroup> {
        None
    }

    fn did_open(&mut self, uri: &str, language_id: &str, version: i32, text: &str);

    /// Full-document sync.
    fn did_change(&mut self, uri: &str, version: i32, text: &str);

    /// Incremental sync: one ranged change. `start`/`end` are pre-edit LSP
    /// positions; `text` is the replacement. (The builtin
    /// advertises full sync, so it never gets these.)
    fn did_change_incremental(
        &mut self,
        _uri: &str,
        _version: i32,
        _start: Position,
        _end: Position,
        _text: &str,
    ) {
    }

    /// Request completions at a position.
    fn completion(&mut self, uri: &str, line: usize, character: usize) -> i64;

    /// Send a generic request. Returns its id, or `None` when unsupported. The
    /// builtin Steel server answers definition/references (plus diagnostics and
    /// completion, handled elsewhere) and declines everything else.
    fn request(&mut self, method: &str, params: Value) -> Option<i64>;

    /// Reply to a server→client request with `result`. (The builtin never
    /// sends server→client requests.)
    fn respond(&mut self, _id: Value, _result: Value) {}

    /// Reply to a server→client request with a JSON-RPC error.
    fn respond_error(&mut self, _id: Value, _code: i64, _message: &str) {}

    fn did_close(&mut self, uri: &str);

    /// `textDocument/didSave`; `text` is included only when the server asked.
    /// (The builtin re-checks on every change already.)
    fn did_save(&mut self, _uri: &str, _text: Option<&str>) {}

    /// `$/cancelRequest` for an in-flight request we no longer want. (The
    /// builtin answers synchronously; nothing is ever in flight.)
    fn cancel(&mut self, _id: i64) {}
}

/// Synthetic notification the reader thread sends once the server's stdout
/// is gone (process exit, crash, or a protocol error), so the editor can fail
/// in-flight requests and allow a restart. Independent of stderr, which may
/// stay open (or never have been piped) after stdout closes.
pub const EXITED_METHOD: &str = "$/macros/exited";

/// Read Content-Length-framed JSON-RPC messages until EOF, forwarding each,
/// then report the exit.
fn read_loop(stdout: std::process::ChildStdout, tx: UnboundedSender<Value>) {
    transport::read_frames(BufReader::new(stdout), &tx);
    let _ = tx.unbounded_send(json!({ "method": EXITED_METHOD }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `begin_shutdown` sends `shutdown` + `exit`, and a well-behaved server
    /// exits on its own (status 0) inside the grace period instead of being
    /// SIGKILLed. A tiny python server stands in for a real one.
    #[cfg(unix)]
    #[test]
    fn begin_shutdown_lets_the_server_exit_cleanly() {
        if std::process::Command::new("python3")
            .arg("-V")
            .output()
            .is_err()
        {
            eprintln!("skipping: python3 not available");
            return;
        }
        let script = r#"
import sys, json
inp = sys.stdin.buffer
while True:
    n = 0
    while True:
        line = inp.readline()
        if not line:
            sys.exit(2)
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            n = int(line.split(b":")[1])
    if json.loads(inp.read(n)).get("method") == "exit":
        sys.exit(0)
"#;
        let dir = std::env::temp_dir().join(format!("macros-lsp-shutdown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("server.py");
        std::fs::write(&path, script).unwrap();
        let command = format!("python3 {}", path.display());
        let (mut client, _rx) = LspClient::start(&command, &dir, &EnvOverrides::default()).unwrap();
        let mut group = client
            .begin_shutdown()
            .expect("external server has a group");
        let status = group.reap_with_grace(std::time::Duration::from_secs(5));
        assert_eq!(status.and_then(|s| s.code()), Some(0));
        assert!(client.begin_shutdown().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_capabilities_advertise_what_we_handle() {
        let caps = client_capabilities();
        assert_eq!(caps["workspace"]["applyEdit"], json!(true));
        assert_eq!(caps["workspace"]["configuration"], json!(true));
        assert_eq!(
            caps["textDocument"]["synchronization"]["didSave"],
            json!(true)
        );
        let code_action = &caps["textDocument"]["codeAction"];
        let kinds = code_action["codeActionLiteralSupport"]["codeActionKind"]["valueSet"]
            .as_array()
            .unwrap();
        for kind in ["quickfix", "refactor", "source", "source.organizeImports"] {
            assert!(kinds.contains(&json!(kind)), "missing kind {kind}");
        }
        assert_eq!(code_action["isPreferredSupport"], json!(true));
        assert_eq!(code_action["resolveSupport"]["properties"], json!(["edit"]));
    }

    #[test]
    fn default_server_replies() {
        let config = json!({ "items": [{ "section": "a" }, { "section": "b" }] });
        assert_eq!(
            default_server_reply("workspace/configuration", &config),
            Ok(json!([null, null]))
        );
        for method in [
            "window/workDoneProgress/create",
            "client/registerCapability",
            "workspace/semanticTokens/refresh",
        ] {
            assert_eq!(default_server_reply(method, &json!({})), Ok(Value::Null));
        }
        let err = default_server_reply("some/unknownThing", &json!({})).unwrap_err();
        assert_eq!(err.0, METHOD_NOT_FOUND);
    }

    #[test]
    fn sync_kind_shapes_and_lenient_capabilities() {
        let sync = |sync: Value| {
            ServerCapabilities::from_initialize(
                &json!({ "capabilities": { "textDocumentSync": sync } }),
            )
            .sync_kind
        };
        assert_eq!(sync(json!(2)), SyncKind::Incremental);
        assert_eq!(sync(json!({ "change": 1 })), SyncKind::Full);
        assert_eq!(sync(json!({ "change": 0 })), SyncKind::None);
        assert_eq!(sync(json!(7)), SyncKind::None);
        // Missing or malformed → full.
        assert_eq!(sync(json!({})), SyncKind::Full);
        assert_eq!(sync(json!({ "change": "x" })), SyncKind::Full);
        assert_eq!(sync(json!("x")), SyncKind::Full);
        assert_eq!(
            ServerCapabilities::from_initialize(&Value::Null),
            ServerCapabilities::default()
        );
        // One malformed capability doesn't sink the others.
        let caps = ServerCapabilities::from_initialize(&json!({ "capabilities": {
            "textDocumentSync": 2,
            "semanticTokensProvider": "bogus",
            "completionProvider": { "triggerCharacters": [".", 3] },
            "codeActionProvider": { "resolveProvider": true },
        } }));
        assert_eq!(caps.sync_kind, SyncKind::Incremental);
        assert!(caps.semantic_legend.is_empty());
        assert_eq!(caps.completion_triggers, vec!["."]);
        assert!(caps.code_action_resolve);
    }

    #[test]
    fn save_option_shapes() {
        let caps = |sync: Value| json!({ "capabilities": { "textDocumentSync": sync } });
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!(2))).save,
            Some(false)
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!({ "change": 2 }))).save,
            None
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!({ "save": true }))).save,
            Some(false)
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!({ "save": false }))).save,
            None
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!({ "save": { "includeText": true } })))
                .save,
            Some(true)
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&caps(json!({ "save": {} }))).save,
            Some(false)
        );
        assert_eq!(
            ServerCapabilities::from_initialize(&json!({ "capabilities": {} })).save,
            None
        );
    }

    #[test]
    fn diagnostics_keep_their_raw_json() {
        let params = json!({ "uri": "file:///a.rs", "diagnostics": [{
            "range": { "start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5} },
            "severity": 2, "message": "unused", "code": "E0001", "source": "rustc",
            "data": { "fix": 7 }
        }] });
        let (_, diags) = parse_diagnostics(&params);
        assert_eq!(diags[0].raw["code"], json!("E0001"));
        assert_eq!(diags[0].raw["source"], json!("rustc"));
        assert_eq!(diags[0].raw["data"], json!({ "fix": 7 }));
        assert_eq!(diags[0].raw, params["diagnostics"][0]);
    }

    #[test]
    fn edit_less_code_actions_are_marked_for_resolve() {
        let result = json!([
            { "title": "Lazy", "kind": "quickfix", "data": { "id": 3 } },
            { "title": "Eager", "edit": { "changes": {} } },
            { "title": "Bare", "command": "do.thing" }
        ]);
        let actions = parse_code_actions(&result);
        assert_eq!(actions[0].resolve.as_ref(), Some(&result[0]));
        assert!(actions[1].resolve.is_none());
        assert!(actions[2].resolve.is_none());
    }

    #[test]
    fn progress_text_formats_begin_and_report() {
        let begin = json!({ "kind": "begin", "title": "Indexing", "percentage": 0 });
        assert_eq!(
            progress_text("rust", "Indexing", &begin),
            "rust: Indexing 0%"
        );
        let report = json!({ "kind": "report", "message": "3/10", "percentage": 30 });
        assert_eq!(
            progress_text("rust", "Indexing", &report),
            "rust: Indexing 3/10 30%"
        );
    }

    #[test]
    fn text_edits_past_line_end_do_not_eat_the_newline() {
        // A server's "end of line" (a large character) must clamp before the
        // terminator, not swallow it and join the next line.
        let edits = [TextEdit {
            start: Position::new(0, 3),
            end: Position::new(0, 999),
            new_text: "!".into(),
        }];
        assert_eq!(apply_edits_to_text("abc\r\ndef\n", &edits), "abc!\r\ndef\n");
        let past_eof = [TextEdit {
            start: Position::new(9, 0),
            end: Position::new(9, 0),
            new_text: "tail".into(),
        }];
        assert_eq!(apply_edits_to_text("ab\ncd", &past_eof), "ab\ncdtail");
    }

    use futures::StreamExt as _;

    #[test]
    fn parse_completion_extracts_detail_and_kind() {
        let result = json!([
            { "label": "foo", "kind": 3,
              "labelDetails": { "detail": "(x: i32)", "description": "bool" } },
            { "label": "bar", "insertText": "bar!", "detail": "a constant" },
            { "label": "begin", "kind": 14 },
        ]);
        let items = parse_completion(&result);
        assert_eq!(items.len(), 3);
        // Function with labelDetails → "fn" + combined signature.
        assert_eq!(items[0].kind.as_deref(), Some("fn"));
        assert_eq!(items[0].detail.as_deref(), Some("(x: i32) bool"));
        // insertText honoured; plain detail fallback; no kind.
        assert_eq!(items[1].insert_text, "bar!");
        assert_eq!(items[1].detail.as_deref(), Some("a constant"));
        assert_eq!(items[1].kind, None);
        // Keyword kind.
        assert_eq!(items[2].kind.as_deref(), Some("kw"));
    }

    #[test]
    fn parse_locations_handles_all_shapes() {
        // Single Location.
        let single = json!({
            "uri": "file:///a.rs",
            "range": { "start": {"line": 3, "character": 5}, "end": {"line": 3, "character": 8} }
        });
        let locs = parse_locations(&single);
        assert_eq!(
            locs,
            vec![Location {
                uri: "file:///a.rs".into(),
                start: Position::new(3, 5),
                end: Position::new(3, 8)
            }]
        );

        // Array of LocationLink (prefers targetSelectionRange).
        let links = json!([{
            "targetUri": "file:///b.rs",
            "targetRange": { "start": {"line": 0, "character": 0}, "end": {"line": 9, "character": 0} },
            "targetSelectionRange": { "start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 7} }
        }]);
        let locs = parse_locations(&links);
        assert_eq!(
            locs,
            vec![Location {
                uri: "file:///b.rs".into(),
                start: Position::new(1, 4),
                end: Position::new(1, 7)
            }]
        );

        // A link without a selection range falls back to targetRange; a
        // malformed entry is skipped, not fatal to the rest.
        let mixed = json!([
            { "targetUri": "file:///c.rs",
              "targetRange": { "start": {"line": 2, "character": 0}, "end": {"line": 4, "character": 1} } },
            { "nope": true },
        ]);
        assert_eq!(
            parse_locations(&mixed),
            vec![Location {
                uri: "file:///c.rs".into(),
                start: Position::new(2, 0),
                end: Position::new(4, 1)
            }]
        );

        // Null → empty.
        assert!(parse_locations(&Value::Null).is_empty());
    }

    #[test]
    fn parse_hover_renders_markup_and_arrays() {
        assert_eq!(
            parse_hover(&json!({ "contents": "plain" })).as_deref(),
            Some("plain")
        );
        assert_eq!(
            parse_hover(&json!({ "contents": { "kind": "markdown", "value": "**x**" } }))
                .as_deref(),
            Some("**x**")
        );
        assert_eq!(
            parse_hover(&json!({ "contents": ["a", { "language": "rust", "value": "b" }] }))
                .as_deref(),
            Some("a\nb")
        );
        assert_eq!(parse_hover(&json!({ "contents": "" })), None);
        assert_eq!(parse_hover(&Value::Null), None);
        // Unrenderable pieces contribute nothing (but don't sink the rest).
        assert_eq!(parse_hover(&json!({ "contents": { "kind": "x" } })), None);
        assert_eq!(
            parse_hover(&json!({ "contents": [1, "a", { "value": 2 }] })).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn parse_symbols_flattens_hierarchy_and_flat() {
        // Hierarchical DocumentSymbol with children → fallback uri + depth.
        let hierarchical = json!([{
            "name": "Foo", "kind": 23,
            "range": { "start": {"line": 0, "character": 0}, "end": {"line": 5, "character": 0} },
            "selectionRange": { "start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 10} },
            "children": [{
                "name": "bar", "kind": 6,
                "range": { "start": {"line": 1, "character": 4}, "end": {"line": 2, "character": 4} },
                "selectionRange": { "start": {"line": 1, "character": 8}, "end": {"line": 1, "character": 11} }
            }]
        }]);
        let syms = parse_symbols(&hierarchical, "file:///f.rs");
        assert_eq!(syms.len(), 2);
        assert_eq!(
            (syms[0].name.as_str(), syms[0].depth, syms[0].start),
            ("Foo", 0, Position::new(0, 7))
        );
        assert_eq!(
            (
                syms[1].name.as_str(),
                syms[1].depth,
                syms[1].container.as_str()
            ),
            ("bar", 1, "Foo")
        );
        assert_eq!(syms[1].uri, "file:///f.rs");

        // Flat SymbolInformation carries its own location.
        let flat = json!([{
            "name": "baz", "kind": 12,
            "location": { "uri": "file:///g.rs", "range": { "start": {"line": 9, "character": 0}, "end": {"line": 9, "character": 3} } }
        }]);
        let syms = parse_symbols(&flat, "file:///f.rs");
        assert_eq!(syms[0].uri, "file:///g.rs");
        assert_eq!(syms[0].start, Position::new(9, 0));
    }

    #[test]
    fn parse_workspace_edit_both_shapes_and_apply() {
        // documentChanges shape.
        let dc = json!({
            "documentChanges": [{
                "textDocument": { "uri": "file:///a.rs", "version": 1 },
                "edits": [
                    { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3} }, "newText": "bar" }
                ]
            }]
        });
        let we = parse_workspace_edit(&dc);
        assert_eq!(we.changes.len(), 1);
        assert_eq!(we.changes[0].0, "file:///a.rs");

        // changes-map shape.
        let map = json!({
            "changes": {
                "file:///a.rs": [
                    { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3} }, "newText": "bar" }
                ]
            }
        });
        let we = parse_workspace_edit(&map);
        assert_eq!(we.changes[0].0, "file:///a.rs");

        // Applying multiple edits to a line, last-first, stays correct.
        let edits = vec![
            TextEdit {
                start: Position::new(0, 0),
                end: Position::new(0, 3),
                new_text: "X".into(),
            },
            TextEdit {
                start: Position::new(0, 4),
                end: Position::new(0, 7),
                new_text: "Y".into(),
            },
        ];
        assert_eq!(apply_edits_to_text("foo bar baz", &edits), "X Y baz");
    }

    #[test]
    fn parse_code_actions_distinguishes_command_and_edit() {
        let result = json!([
            { "title": "Fix it", "edit": { "changes": { "file:///a.rs": [
                { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1} }, "newText": "z" }
            ] } } },
            { "title": "Run", "command": "do.thing", "arguments": [1, 2] },
            { "title": "Nested", "command": { "command": "nested.cmd", "arguments": ["a"] } }
        ]);
        let actions = parse_code_actions(&result);
        assert_eq!(actions.len(), 3);
        assert!(actions[0].edit.is_some() && actions[0].command.is_none());
        assert_eq!(actions[1].command.as_ref().unwrap().0, "do.thing");
        assert_eq!(actions[2].command.as_ref().unwrap().0, "nested.cmd");

        let help = json!({ "signatures": [{ "label": "fn foo(x: i32)" }], "activeSignature": 0 });
        assert_eq!(
            parse_signature_help(&help).as_deref(),
            Some("fn foo(x: i32)")
        );
    }

    #[test]
    fn parse_call_hierarchy_extracts_items() {
        let incoming = json!([{
            "from": {
                "name": "caller", "uri": "file:///c.rs",
                "range": { "start": {"line": 10, "character": 0}, "end": {"line": 12, "character": 0} },
                "selectionRange": { "start": {"line": 10, "character": 3}, "end": {"line": 10, "character": 9} }
            },
            "fromRanges": []
        }]);
        let calls = parse_call_hierarchy(&incoming, CallDirection::Incoming);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "caller");
        assert_eq!(calls[0].1.start, Position::new(10, 3)); // prefers selectionRange
        assert_eq!(calls[0].1.uri, "file:///c.rs");
        // Wrong key / empty → nothing.
        assert!(parse_call_hierarchy(&incoming, CallDirection::Outgoing).is_empty());
        assert!(parse_call_hierarchy(&Value::Null, CallDirection::Incoming).is_empty());
    }

    #[test]
    fn decode_semantic_tokens_delta_decodes() {
        let legend = vec![
            "function".to_string(),
            "variable".to_string(),
            "keyword".to_string(),
        ];
        // Token A: line 0 col 0 len 3 type function
        // Token B: same line, +4 cols, len 2, type variable
        // Token C: +2 lines, col 1, len 5, type keyword
        let result = json!({ "data": [0,0,3,0,0,  0,4,2,1,0,  2,1,5,2,0] });
        let toks = decode_semantic_data(&semantic_data(&result), &legend);
        assert_eq!(
            toks,
            vec![
                (0, 0, 3, "function".to_string()),
                (0, 4, 2, "variable".to_string()),
                (2, 1, 5, "keyword".to_string()),
            ]
        );

        // Delta: splice [start=5, deleteCount=5] with a new variable token,
        // producing function + variable (the second token replaced).
        let delta = json!({ "resultId": "2", "edits": [{ "start": 5, "deleteCount": 5, "data": [0,4,2,1,0] }] });
        let merged = apply_semantic_delta(&semantic_data(&result), &delta);
        let toks = decode_semantic_data(&merged, &legend);
        assert_eq!(toks[1], (0, 4, 2, "variable".to_string()));
        assert_eq!(semantic_result_id(&delta).as_deref(), Some("2"));

        // A hostile/buggy deleteCount clamps to the end rather than panicking.
        let huge = json!({ "edits": [{ "start": 5, "deleteCount": u64::MAX, "data": [] }] });
        let clipped = apply_semantic_delta(&semantic_data(&result), &huge);
        assert_eq!(clipped, vec![0, 0, 3, 0, 0]);

        // Legend parse from an initialize result.
        let init = json!({ "capabilities": { "semanticTokensProvider": {
            "legend": { "tokenTypes": ["a", "b"], "tokenModifiers": [] }
        } } });
        assert_eq!(
            ServerCapabilities::from_initialize(&init).semantic_legend,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn prepare_rename_all_shapes() {
        // Plain Range.
        let r = json!({ "start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 9} });
        assert_eq!(
            parse_prepare_rename(&r),
            Some(PrepareRename {
                placeholder: None,
                range: Some((Position::new(2, 4), Position::new(2, 9)))
            })
        );
        // {range, placeholder}.
        let rp = json!({ "range": r, "placeholder": "foo" });
        assert_eq!(
            parse_prepare_rename(&rp).unwrap().placeholder.as_deref(),
            Some("foo")
        );
        // defaultBehavior.
        assert_eq!(
            parse_prepare_rename(&json!({ "defaultBehavior": true })),
            Some(PrepareRename {
                placeholder: None,
                range: None
            })
        );
        // null / defaultBehavior:false / anything else → not renameable.
        assert_eq!(parse_prepare_rename(&Value::Null), None);
        assert_eq!(
            parse_prepare_rename(&json!({ "defaultBehavior": false })),
            None
        );
        assert_eq!(parse_prepare_rename(&json!({ "x": 1 })), None);
        // capability flag.
        let init = json!({ "capabilities": { "renameProvider": { "prepareProvider": true } } });
        assert!(ServerCapabilities::from_initialize(&init).prepare_rename);
        assert!(
            !ServerCapabilities::from_initialize(
                &json!({ "capabilities": { "renameProvider": true } })
            )
            .prepare_rename
        );
    }

    #[test]
    fn completion_triggers_parse_from_capabilities() {
        let init = json!({
            "capabilities": { "completionProvider": { "triggerCharacters": [".", "#", "~"] } }
        });
        assert_eq!(
            ServerCapabilities::from_initialize(&init).completion_triggers,
            vec![".", "#", "~"]
        );
        // No completionProvider, or no triggerCharacters → empty.
        assert!(
            ServerCapabilities::from_initialize(&json!({ "capabilities": {} }))
                .completion_triggers
                .is_empty()
        );
        assert!(
            ServerCapabilities::from_initialize(&json!({
                "capabilities": { "completionProvider": {} }
            }))
            .completion_triggers
            .is_empty()
        );
    }

    #[test]
    fn completion_detail_and_label_collapse_newlines() {
        // ocamllsp puts multi-line type signatures in `detail`; the popup renders
        // label+detail on one line via `shape_line`, which panics on a newline.
        let item = &parse_completion(&json!([{
            "label": "map",
            "detail": "('a -> 'b) ->\n  'a list ->\n  'b list",
            "insertText": "map"
        }]))[0];
        assert!(!item.label.contains('\n'));
        let detail = item.detail.as_deref().unwrap();
        assert!(!detail.contains('\n') && !detail.contains('\t'));
        assert_eq!(detail, "('a -> 'b) -> 'a list -> 'b list");

        // A newline in the label is collapsed for display, but a missing
        // insertText still inserts the raw label text.
        let item = &parse_completion(&json!([{ "label": "a\nb" }]))[0];
        assert_eq!(item.label, "a b");
        assert_eq!(item.insert_text, "a\nb");
    }

    #[test]
    fn completion_resolve_and_code_lens() {
        // Resolve fills documentation + additionalTextEdits onto the item.
        let mut item = parse_completion(&json!([{ "label": "foo" }]))[0].clone();
        assert!(item.documentation.is_none() && !item.resolved);
        let resolved = json!({
            "documentation": { "kind": "markdown", "value": "Does the thing." },
            "additionalTextEdits": [
                { "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0} }, "newText": "use x;\n" }
            ]
        });
        merge_resolved_completion(&mut item, &resolved);
        assert_eq!(item.documentation.as_deref(), Some("Does the thing."));
        assert_eq!(item.additional_edits.len(), 1);
        assert!(item.resolved);

        // Code lens: inlined command vs needs-resolve.
        let lenses = parse_code_lenses(&json!([
            { "range": { "start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 4} },
              "command": { "title": "3 refs", "command": "x" } },
            { "range": { "start": {"line": 8, "character": 0}, "end": {"line": 8, "character": 4} } }
        ]));
        assert_eq!(lenses.len(), 2);
        assert_eq!(lenses[0].title.as_deref(), Some("3 refs"));
        assert_eq!((lenses[0].line, lenses[1].title.clone()), (3, None));
        assert_eq!(
            parse_code_lens_title(&json!({ "command": { "title": "impl" } })).as_deref(),
            Some("impl")
        );
    }

    #[test]
    fn same_position_inserts_apply_in_array_order() {
        // LSP: inserts at one position appear in the result in array order.
        let ins = |t: &str| TextEdit {
            start: Position::new(0, 3),
            end: Position::new(0, 3),
            new_text: t.into(),
        };
        assert_eq!(
            apply_edits_to_text("abcdef", &[ins("1"), ins("2"), ins("3")]),
            "abc123def"
        );
        // An insert and a replace starting at the same position: the insert
        // (first in the array) precedes the replacement text.
        let edits = [
            ins("<"),
            TextEdit {
                start: Position::new(0, 3),
                end: Position::new(0, 4),
                new_text: "D".into(),
            },
        ];
        assert_eq!(apply_edits_to_text("abcdef", &edits), "abc<Def");
        // The other array order: the replacement first, then the insert at
        // its start — the insert must survive and follow it.
        let edits = [edits[1].clone(), edits[0].clone()];
        assert_eq!(apply_edits_to_text("abcdef", &edits), "abcD<ef");
    }

    #[test]
    fn overlapping_edits_do_not_split_a_codepoint() {
        // Overlapping ranges are a server bug, but must not panic: here the
        // second edit ends inside text the first one replaced with a
        // multi-byte character.
        let edit = |s: usize, e: usize, t: &str| TextEdit {
            start: Position::new(0, s),
            end: Position::new(0, e),
            new_text: t.into(),
        };
        let out = apply_edits_to_text("abcdefgh", &[edit(2, 3, "é"), edit(0, 3, "x")]);
        assert_eq!(out, "xédefgh");
    }

    #[test]
    fn completion_text_edit_wins_and_resolved_detail_is_single_line() {
        let item = &parse_completion(&json!([{
            "label": "foo",
            "insertText": "wrong",
            "textEdit": {
                "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1} },
                "newText": "right"
            }
        }]))[0];
        assert_eq!(item.insert_text, "right");

        let mut item = parse_completion(&json!([{ "label": "map" }]))[0].clone();
        merge_resolved_completion(&mut item, &json!({ "detail": "'a ->\n  'b" }));
        assert_eq!(item.detail.as_deref(), Some("'a -> 'b"));
    }

    #[test]
    fn spawn_with_missing_cwd_reports_the_directory() {
        let missing = Path::new("/definitely/not/a/real/dir/macros-test");
        let err = LspClient::start("sh", missing, &Default::default())
            .err()
            .unwrap();
        assert!(err.contains("working directory"), "{err}");
        assert!(!err.contains("not found in PATH"), "{err}");
    }

    #[test]
    fn uri_encoding_matches_url_crate_and_normalizes() {
        // Characters the `url` crate leaves alone in file paths stay literal.
        assert_eq!(
            path_to_uri(Path::new("/tmp/a@b+c=d,e;f:g!h$i&j'k(l)m*n[o]p~q.rs")),
            "file:///tmp/a@b+c=d,e;f:g!h$i&j'k(l)m*n[o]p~q.rs"
        );
        assert_eq!(
            path_to_uri(Path::new("/tmp/a b#c?d%e{f}g`h\"i<j>.rs")),
            "file:///tmp/a%20b%23c%3Fd%25e%7Bf%7Dg%60h%22i%3Cj%3E.rs"
        );
        // A server URI escaping more (or less, or lower-case hex) than we do
        // normalises to ours, so diagnostics keyed by it match.
        let ours = path_to_uri(Path::new("/tmp/my dir/@scope/a.ts"));
        assert_eq!(normalize_uri("file:///tmp/my%20dir/%40scope/a.ts"), ours);
        let (uri, _) = parse_diagnostics(&json!({
            "uri": "file:///tmp/my%20dir/%40scope/a.ts", "diagnostics": []
        }));
        assert_eq!(uri, ours);
        assert_eq!(normalize_uri("untitled:Untitled-1"), "untitled:Untitled-1");
    }

    #[test]
    fn uri_path_roundtrip() {
        assert_eq!(uri_to_path("file:///Users/x/a.rs"), "/Users/x/a.rs");
        assert_eq!(uri_to_path("/already/a/path"), "/already/a/path");
    }

    #[test]
    fn uri_percent_encoding_roundtrips() {
        // A plain path is untouched apart from the scheme.
        assert_eq!(
            path_to_uri(Path::new("/Users/x/a.rs")),
            "file:///Users/x/a.rs"
        );
        // Spaces and non-ASCII must be percent-encoded on the way out (that's
        // what rust-analyzer et al. send back) and decoded on the way in.
        let space = Path::new("/Users/x/my project/a b.rs");
        assert_eq!(path_to_uri(space), "file:///Users/x/my%20project/a%20b.rs");
        assert_eq!(
            uri_to_path(&path_to_uri(space)),
            "/Users/x/my project/a b.rs"
        );

        let unicode = Path::new("/tmp/café/naïve.rs");
        assert_eq!(path_to_uri(unicode), "file:///tmp/caf%C3%A9/na%C3%AFve.rs");
        assert_eq!(uri_to_path(&path_to_uri(unicode)), "/tmp/café/naïve.rs");

        // Other reserved characters round-trip too.
        let odd = Path::new("/tmp/a#b?c&d.rs");
        assert_eq!(uri_to_path(&path_to_uri(odd)), "/tmp/a#b?c&d.rs");

        // Decoding tolerates malformed escapes (passed through literally).
        assert_eq!(uri_to_path("file:///x/100%zz"), "/x/100%zz");
        assert_eq!(uri_to_path("file:///x/50%"), "/x/50%");
    }

    #[test]
    #[ignore = "spawns the real rust-analyzer; run with --ignored"]
    fn rust_analyzer_responds_to_initialize() {
        let root = std::env::current_dir().unwrap();
        let (_client, mut rx) = LspClient::start("rust-analyzer", &root, &Default::default())
            .expect("rust-analyzer should spawn");
        // Blocks until the server sends its first framed message — the
        // initialize response. Exercises spawn + framing + handshake end to end.
        let message = futures::executor::block_on(rx.next()).expect("a message from the server");
        assert_eq!(message["jsonrpc"], json!("2.0"));
    }
}
