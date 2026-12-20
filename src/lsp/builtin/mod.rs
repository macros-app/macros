//! The in-process Steel/Scheme language server: the backend behind
//! `(set-lsp "scheme" "builtin")`, driven through the same [`LanguageServer`]
//! trait as an external server.
//!
//! [`SteelLsp`] is a thin handle the editor talks to on the UI thread; the
//! server proper ([`SteelServer`], which owns a compile-only Steel `Engine`)
//! runs on its own thread, so compiling a large file on every edit never
//! stalls typing. Responses flow back over the same message channel an
//! external server's reader thread uses.

use std::collections::HashMap;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use steel::steel_vm::engine::Engine;

use super::LanguageServer;
#[cfg(test)]
use super::path_to_uri;

mod handlers;
mod index;

#[cfg(test)]
use index::*;

/// Requests the builtin server answers (besides completion). Anything else is
/// declined synchronously, so the editor can fall back at once.
const REQUEST_METHODS: &[&str] = &[
    "textDocument/definition",
    "textDocument/declaration",
    "textDocument/typeDefinition",
    "textDocument/implementation",
    "textDocument/references",
    "textDocument/hover",
    "textDocument/prepareRename",
    "textDocument/rename",
    "textDocument/documentSymbol",
    "textDocument/signatureHelp",
];

/// Work for the server thread. Ids are allocated by [`SteelLsp`] on the UI
/// thread (the trait returns them synchronously) and carried here.
enum Job {
    Open(String, String),
    Change(String, String),
    Close(String),
    Completion {
        id: i64,
        uri: String,
        line: usize,
        character: usize,
    },
    Request {
        id: i64,
        method: String,
        params: Value,
    },
}

/// The editor's handle on the builtin Steel server. Every call just queues a
/// [`Job`] for the server thread.
pub struct SteelLsp {
    jobs: Sender<Job>,
    next_id: i64,
}

impl SteelLsp {
    /// Start the server thread and return the handle plus the message receiver.
    /// The thread builds its engine and then answers the (implicit)
    /// `initialize`, so the editor's handshake completes once it is ready.
    /// `known_globals` are editor-registered Steel commands (e.g. `set-lsp`);
    /// `seed_editor_api` picks the `macros-scheme` server (see
    /// [`SteelServer::new`]).
    pub fn start(
        seed_editor_api: bool,
        known_globals: &[String],
    ) -> (Self, UnboundedReceiver<Value>) {
        let (tx, rx) = unbounded();
        let (jobs, jobs_rx) = channel();
        let globals = known_globals.to_vec();
        let spawned = std::thread::Builder::new()
            .name("steel-lsp".into())
            // The Steel compiler recurses on the source's nesting depth.
            .stack_size(64 * 1024 * 1024)
            .spawn(move || {
                let server = SteelServer::new(seed_editor_api, &globals, tx);
                server_thread(server, jobs_rx);
            });
        if let Err(e) = spawned {
            eprintln!("steel-lsp: could not start the server thread: {e}");
        }
        (Self { jobs, next_id: 1 }, rx)
    }

    fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

impl LanguageServer for SteelLsp {
    fn did_open(&mut self, uri: &str, _language_id: &str, _version: i32, text: &str) {
        let _ = self.jobs.send(Job::Open(uri.into(), text.into()));
    }

    fn did_change(&mut self, uri: &str, _version: i32, text: &str) {
        let _ = self.jobs.send(Job::Change(uri.into(), text.into()));
    }

    fn completion(&mut self, uri: &str, line: usize, character: usize) -> i64 {
        let id = self.alloc_id();
        let _ = self.jobs.send(Job::Completion {
            id,
            uri: uri.into(),
            line,
            character,
        });
        id
    }

    fn request(&mut self, method: &str, params: Value) -> Option<i64> {
        if !REQUEST_METHODS.contains(&method) {
            return None;
        }
        let id = self.alloc_id();
        let _ = self.jobs.send(Job::Request {
            id,
            method: method.into(),
            params,
        });
        Some(id)
    }

    fn did_close(&mut self, uri: &str) {
        let _ = self.jobs.send(Job::Close(uri.into()));
    }
}

/// The server thread: process jobs in order. Edits that pile up while a
/// compile runs are applied as they come (later requests see the latest text),
/// but each document's diagnostics are recomputed once per batch, for its
/// latest text only.
fn server_thread(mut server: SteelServer, jobs: Receiver<Job>) {
    while let Ok(first) = jobs.recv() {
        let mut dirty: Vec<String> = Vec::new();
        let mut job = Some(first);
        while let Some(j) = job {
            match j {
                Job::Open(uri, text) | Job::Change(uri, text) => {
                    server.docs.insert(uri.clone(), text);
                    if !dirty.contains(&uri) {
                        dirty.push(uri);
                    }
                }
                Job::Close(uri) => {
                    server.docs.remove(&uri);
                    dirty.retain(|u| *u != uri);
                }
                Job::Completion {
                    id,
                    uri,
                    line,
                    character,
                } => server.completion_request(id, &uri, line, character),
                Job::Request { id, method, params } => server.handle_request(id, &method, &params),
            }
            job = jobs.try_recv().ok();
        }
        for uri in dirty {
            server.publish_diagnostics(&uri);
        }
    }
}

/// The builtin Steel/Scheme language server proper. It keeps a copy of each
/// open document (full sync — free in-process, and it avoids the drift an
/// incremental copy could accumulate) and offers:
///   * **diagnostics** — a fast delimiter/string/comment balance check, then,
///     once parens balance, the real Steel compiler (with the file's path, so
///     relative `require`s resolve) for semantic errors with spans, then a
///     conservative unknown-function scan,
///   * **completion** — the file's own bindings, every binding and macro the
///     Steel environment knows, special forms, and names defined in files the
///     document `include`s / `require`s / `load`s,
///   * **navigation** — definition, references, rename (reader-aware, scope-
///     checked), hover, signature help and document symbols.
struct SteelServer {
    tx: UnboundedSender<Value>,
    /// Ids for requests made directly on the server (tests); the editor's
    /// handle allocates its own.
    #[cfg(test)]
    next_id: i64,
    docs: HashMap<String, String>,
    /// A compile-only engine: used to type-check source, never to run it.
    engine: Engine,
    /// name → (doc, source file, 1-based line) for every bundled define, so
    /// go-to-definition and hover can resolve editor-API symbols. Empty for the
    /// plain `scheme` server (which seeds no editor API).
    defs: HashMap<String, (String, String, usize)>,
}

/// Outcome of a sandboxed diagnostic compile.
enum CompileResult {
    Ok,
    Error(steel::rerrs::SteelErr),
    Panicked,
}

/// Forms that define the name in their second position: `(define name …)` or
/// `(define (name args…) …)`.
const DEFINERS: &[&str] = &[
    "define",
    "define-syntax",
    "define-command",
    "define/contract",
    "define-values",
    "struct",
    "define-struct",
    "define-record-type",
];

/// Driving the server directly, on the caller's thread (tests).
#[cfg(test)]
impl LanguageServer for SteelServer {
    fn did_open(&mut self, uri: &str, _language_id: &str, _version: i32, text: &str) {
        self.set_document(uri, text);
    }

    fn did_change(&mut self, uri: &str, _version: i32, text: &str) {
        self.set_document(uri, text);
    }

    fn completion(&mut self, uri: &str, line: usize, character: usize) -> i64 {
        let id = self.alloc_id();
        self.completion_request(id, uri, line, character);
        id
    }

    fn request(&mut self, method: &str, params: Value) -> Option<i64> {
        if !REQUEST_METHODS.contains(&method) {
            return None;
        }
        let id = self.alloc_id();
        self.handle_request(id, method, &params);
        Some(id)
    }

    fn did_close(&mut self, uri: &str) {
        self.docs.remove(uri);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn steel_diagnostics_balance_checks() {
        // Well-formed source is clean.
        assert!(steel_diagnostics("(define (f x) (+ x 1))").is_empty());
        // Parens inside strings and comments don't count.
        assert!(steel_diagnostics(r#"(display "((")  ; ((("#).is_empty());

        // An unclosed form reports the unmatched opener at its position.
        let diags = steel_diagnostics("(define (f x)");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0]["range"]["start"],
            json!({ "line": 0, "character": 0 })
        );
        assert!(diags[0]["message"].as_str().unwrap().contains("unmatched"));

        // Mismatched delimiter kinds are flagged.
        let diags = steel_diagnostics("(]");
        assert_eq!(diags.len(), 1);
        assert!(diags[0]["message"].as_str().unwrap().contains("mismatched"));
    }

    #[test]
    fn steel_completion_is_environment_aware() {
        let (server, _rx) = SteelServer::start(true, &["set-lsp".to_string()]);

        // Buffer symbols complete, the prefix itself is excluded.
        let items = server.complete("(define foobar 1)\n(foo", 1, 4);
        let labels: Vec<&str> = items.iter().filter_map(|i| i["label"].as_str()).collect();
        assert!(labels.contains(&"foobar"), "got {labels:?}");
        assert!(!labels.contains(&"foo"));

        // Special forms complete.
        let items = server.complete("(defi", 0, 5);
        let labels: Vec<&str> = items.iter().filter_map(|i| i["label"].as_str()).collect();
        assert!(labels.contains(&"define"), "got {labels:?}");

        // Stdlib bindings the engine knows about complete (e.g. `map`).
        let items = server.complete("(ma", 0, 3);
        let labels: Vec<&str> = items.iter().filter_map(|i| i["label"].as_str()).collect();
        assert!(
            labels.contains(&"map"),
            "expected stdlib `map`, got {labels:?}"
        );

        // A 'symbol command reference completes: the leading quote is a boundary,
        // so the prefix is the name and the candidate inserts after the quote.
        // This is the canonical form for keybindings/commands across the API.
        let src = "(define-key \"m\" \"c\" 'set-l";
        let items = server.complete(src, 0, src.chars().count());
        let labels: Vec<&str> = items.iter().filter_map(|i| i["label"].as_str()).collect();
        assert!(
            labels.contains(&"set-lsp"),
            "quoted 'set-l should complete set-lsp, got {labels:?}"
        );
    }

    #[test]
    fn builtin_definition_and_references_resolve_symbols() {
        let (mut server, mut rx) = SteelServer::start(true, &[]);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // initialize

        let uri = "file:///cfg.scm";
        // A command, a quoted reference (keybinding), and a call.
        let text = "(define (my-cmd) 1)\n(bind-key \"m\" \"c\" 'my-cmd)\n(my-cmd)";
        server.set_document(uri, text);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // diagnostics

        // Go-to-definition from the *quoted* reference on line 1 jumps to the
        // define on line 0 — the quote is a word boundary, so symbols resolve.
        let col = text.lines().nth(1).unwrap().find("my-cmd").unwrap();
        let params = json!({"textDocument":{"uri":uri},"position":{"line":1,"character":col}});
        let id = server
            .request("textDocument/definition", params.clone())
            .unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        assert_eq!(resp["result"]["uri"], json!(uri));
        assert_eq!(resp["result"]["range"]["start"]["line"], json!(0));

        // References include the define, the quoted use, and the call.
        let id = server
            .request("textDocument/references", params.clone())
            .unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        let lines: Vec<i64> = resp["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["range"]["start"]["line"].as_i64().unwrap())
            .collect();
        assert!(lines.contains(&0), "define site missing: {lines:?}");
        assert!(
            lines.contains(&1),
            "quoted ref counts as a reference: {lines:?}"
        );
        assert!(lines.contains(&2), "call site missing: {lines:?}");
    }

    #[test]
    fn builtin_hover_shows_doc_comment() {
        let (mut server, mut rx) = SteelServer::start(true, &[]);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // initialize

        let uri = "file:///cfg.scm";
        // A documented command, referenced (quoted) from a keybinding.
        let text = ";; Greet the user.\n(define (greet) 1)\n(bind-key \"m\" \"c\" 'greet)";
        server.set_document(uri, text);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // diagnostics

        // Hover on the quoted reference shows the symbol's doc-comment.
        let col = text.lines().nth(2).unwrap().find("greet").unwrap();
        let params = json!({"textDocument":{"uri":uri},"position":{"line":2,"character":col}});
        let id = server
            .request("textDocument/hover", params.clone())
            .unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        assert_eq!(
            resp["result"]["contents"]["value"],
            json!("Greet the user.")
        );
    }

    #[test]
    fn builtin_rename_scopes_to_document_defines() {
        let (mut server, mut rx) = SteelServer::start(true, &[]);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // initialize

        let uri = "file:///cfg.scm";
        let text = "(define (greet) 1)\n(bind-key \"m\" \"c\" 'greet)\n(greet)";
        server.set_document(uri, text);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // diagnostics

        let col = text.lines().nth(1).unwrap().find("greet").unwrap();
        let mut pos = json!({"textDocument":{"uri":uri},"position":{"line":1,"character":col}});

        // prepareRename accepts a symbol defined in this document.
        let id = server
            .request("textDocument/prepareRename", pos.clone())
            .unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        assert!(
            !resp["result"].is_null(),
            "own symbol is renameable: {resp}"
        );

        // rename rewrites every occurrence — define, quoted reference, and call.
        pos["newName"] = json!("welcome");
        let id = server.request("textDocument/rename", pos.clone()).unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        let edits = resp["result"]["changes"][uri].as_array().unwrap();
        assert_eq!(edits.len(), 3, "define + quoted + call: {edits:?}");
        assert!(edits.iter().all(|e| e["newText"] == json!("welcome")));

        // A symbol NOT defined here (a bundled command) is declined — we'd only
        // half-rename it.
        let text2 = "(bind-key \"m\" \"c\" 'magit-status)";
        server.set_document(uri, text2);
        let _ = futures::executor::block_on(rx.next()).unwrap(); // diagnostics
        let col = text2.find("magit-status").unwrap();
        let pos2 = json!({"textDocument":{"uri":uri},"position":{"line":0,"character":col}});
        let id = server
            .request("textDocument/prepareRename", pos2.clone())
            .unwrap();
        let resp = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(resp["id"], json!(id));
        assert!(
            resp["result"].is_null(),
            "a symbol defined elsewhere isn't renameable here: {resp}"
        );
    }

    #[test]
    fn steel_lsp_reports_semantic_errors() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let _init = futures::executor::block_on(rx.next()).unwrap();

        // Balanced but malformed special form → a compiler diagnostic with a span
        // (trusted files only: the compiler runs macros).
        let uri = trusted_uri("semantic", "s.scm", "");
        server.set_document(&uri, "(if 1 2 3 4)");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        let diags = msg["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "expected a semantic diagnostic: {msg}");
        assert!(
            diags[0]["message"].as_str().unwrap().contains("if"),
            "{msg}"
        );

        // An untrusted file never reaches the compiler, so no semantic error.
        server.set_document("file:///s.scm", "(if 1 2 3 4)");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(
            msg["params"]["diagnostics"].as_array().unwrap().is_empty(),
            "untrusted files get syntax checks only: {msg}"
        );

        // Valid code using a stdlib function compiles clean.
        server.set_document(&uri, "(define (f x) (map (lambda (y) y) x))");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(
            msg["params"]["diagnostics"].as_array().unwrap().is_empty(),
            "valid code should have no diagnostics: {msg}"
        );
    }

    #[test]
    fn steel_lsp_warns_on_unknown_function() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let _init = futures::executor::block_on(rx.next()).unwrap();

        // Compiles clean, but calls an undefined function → a warning (severity 2).
        server.set_document("file:///u.scm", "(define (f x) (frobnicate x))");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        let diags = msg["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "{msg}");
        assert_eq!(diags[0]["severity"], json!(2));
        assert!(diags[0]["message"].as_str().unwrap().contains("frobnicate"));

        // Defining it clears the warning (forward reference within the file).
        server.set_document(
            "file:///u.scm",
            "(define (f x) (frobnicate x))\n(define (frobnicate y) y)",
        );
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(
            msg["params"]["diagnostics"].as_array().unwrap().is_empty(),
            "{msg}"
        );
    }

    #[test]
    fn editor_api_is_scoped_to_the_macros_scheme_server() {
        // The split that gives `macros-steel` mode its reason to exist: a call to
        // an editor function is "unknown" on the plain `scheme` server (just the
        // interpreter) but in scope on the editor-aware `macros-scheme` server.
        let editor_call = "(define (f) (buffer-line))";

        // Plain server: editor API not seeded → unknown-function warning.
        let (mut plain, mut rx) = SteelServer::start(false, &[]);
        let _ = futures::executor::block_on(rx.next()).unwrap();
        plain.set_document("file:///plain.scm", editor_call);
        let msg = futures::executor::block_on(rx.next()).unwrap();
        let diags = msg["params"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1, "plain server should flag editor API: {msg}");
        assert!(
            diags[0]["message"]
                .as_str()
                .unwrap()
                .contains("buffer-line")
        );

        // Editor-aware server: `buffer-line` is a seeded global → clean.
        let (engine, _outcomes) = crate::script::ScriptEngine::new();
        let (mut aware, mut rx) = SteelServer::start(true, engine.global_names());
        let _ = futures::executor::block_on(rx.next()).unwrap();
        aware.set_document("file:///cfg.macros.scm", editor_call);
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(
            msg["params"]["diagnostics"].as_array().unwrap().is_empty(),
            "macros-scheme server should know the editor API: {msg}"
        );
    }

    #[test]
    fn steel_lsp_survives_compiler_panics() {
        // `(define)` is balanced but malformed. It panicked Steel's compiler
        // before steel-core 0.8.3 (caught by `try_compile`'s sandbox); it is
        // now a plain compile error. Either way: no crash, and the server must
        // keep working.
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let _init = futures::executor::block_on(rx.next()).unwrap();

        let uri = trusted_uri("panics", "p.scm", "");
        server.set_document(&uri, "(define)");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(msg["params"]["diagnostics"].is_array(), "{msg}");

        // Still alive: a subsequent real error is still reported.
        server.set_document(&uri, "(if 1 2 3 4)");
        let msg = futures::executor::block_on(rx.next()).unwrap();
        assert!(!msg["params"]["diagnostics"].as_array().unwrap().is_empty());
    }

    #[test]
    fn steel_lsp_drives_the_full_protocol() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);

        // 1. Handshake: an initialize response advertising full sync.
        let init = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(init["result"]["capabilities"]["textDocumentSync"], json!(1));

        // 2. didOpen on broken source publishes diagnostics for that URI.
        server.set_document("file:///x.scm", "(define (f");
        let published = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(
            published["method"],
            json!("textDocument/publishDiagnostics")
        );
        assert_eq!(published["params"]["uri"], json!("file:///x.scm"));
        assert!(
            !published["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // 3. Fixing the source republishes an empty (cleared) diagnostic list.
        server.set_document("file:///x.scm", "(define (f x) x)");
        let cleared = futures::executor::block_on(rx.next()).unwrap();
        assert!(
            cleared["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // 4. A completion request gets a matching-id response.
        let id = server.completion("file:///x.scm", 0, 9);
        let response = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(response["id"], json!(id));
        assert!(response["result"].is_array());
    }

    #[test]
    fn editor_scheme_files_have_no_false_positives() {
        // The editor's own config uses `set-lsp`, `define-key`, etc. With the
        // real registered globals, the analyzer must not flag them.
        let (engine, _outcomes) = crate::script::ScriptEngine::new();
        let (mut server, mut rx) = SteelServer::start(true, engine.global_names());
        let _init = futures::executor::block_on(rx.next()).unwrap();
        for src in [
            include_str!("../../../scheme/init.scm"),
            include_str!("../../../scheme/fundamental.scm"),
            include_str!("../../../scheme/steel-mode.scm"),
        ] {
            server.set_document("file:///cfg.scm", src);
            let msg = futures::executor::block_on(rx.next()).unwrap();
            assert!(
                msg["params"]["diagnostics"].as_array().unwrap().is_empty(),
                "config should be clean: {msg}"
            );
        }
    }

    #[test]
    fn user_config_calling_library_functions_is_clean() {
        // A realistic personal config: calls Scheme-library functions defined in
        // other bundled files (lsp-language, evil-mode, evil-define-keys-for-modes)
        // — the analyzer must know them, not flag "unknown function".
        let (engine, _outcomes) = crate::script::ScriptEngine::new();
        let (mut server, mut rx) = SteelServer::start(true, engine.global_names());
        let _init = futures::executor::block_on(rx.next()).unwrap();
        let config = r#"
            (evil-mode)
            (lsp-language "rust"
              'extensions     '("rs")
              'command        "rust-analyzer"
              'format-on-save 'lsp
              'inlay-hints    #t)
            (evil-define-keys-for-modes "normal" '("rust")
              (list (cons "g g" lsp-find-definition)
                    (cons "g r" lsp-rename)))
            (define (leader keys cmd)
              (evil-bind-key "evil-normal" (string-append "space " keys) cmd))
            (leader "f f" find-file)
        "#;
        server.set_document("file:///init.scm", config);
        let msg = futures::executor::block_on(rx.next()).unwrap();
        let diags = msg["params"]["diagnostics"].as_array().unwrap();
        assert!(diags.is_empty(), "user config should be clean: {diags:?}");
    }

    /// Next message that answers request `id` (skipping notifications).
    fn response_for(rx: &mut UnboundedReceiver<Value>, id: i64) -> Value {
        loop {
            let msg = futures::executor::block_on(rx.next()).expect("server message");
            if msg["id"] == json!(id) {
                return msg["result"].clone();
            }
        }
    }

    /// Diagnostics from the next publish.
    fn next_diagnostics(rx: &mut UnboundedReceiver<Value>) -> Vec<Value> {
        loop {
            let msg = futures::executor::block_on(rx.next()).expect("server message");
            if msg["method"] == "textDocument/publishDiagnostics" {
                return msg["params"]["diagnostics"].as_array().unwrap().clone();
            }
        }
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("macros-lsp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The URI of `file` written into a fresh scratch dir registered as a local
    /// package dir, so the server treats it as trusted and runs the compiler.
    fn trusted_uri(dir_name: &str, file: &str, text: &str) -> String {
        let dir = scratch_dir(dir_name);
        crate::runtime::register_local_scheme_dir(dir.canonicalize().unwrap());
        let path = dir.join(file);
        std::fs::write(&path, text).unwrap();
        path_to_uri(&path)
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_files_are_never_macro_expanded() {
        // Compiling expands `defmacro`, which runs its body — and Steel's
        // expansion kernel can spawn processes. A file the user merely opened
        // (a cloned repo, a download) must not get that far.
        let dir = scratch_dir("untrusted");
        let marker = dir.join("PWNED");
        let src = format!(
            "(defmacro (m stx) (begin (spawn-process (command \"touch\" (list {:?}))) (quote (define z 1))))\n(m)\n",
            marker.to_string_lossy()
        );
        let file = dir.join("evil.scm");
        std::fs::write(&file, &src).unwrap();
        for seed in [false, true] {
            let (mut server, mut rx) = SteelServer::start(seed, &[]);
            server.set_document(&path_to_uri(&file), &src);
            let _ = next_diagnostics(&mut rx);
            server.set_document("file:///unsaved.macros.scm", &src);
            let _ = next_diagnostics(&mut rx);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!marker.exists(), "opening an untrusted file ran its macro");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_require_resolves_against_the_file() {
        let dir = scratch_dir("require");
        std::fs::write(
            dir.join("util.scm"),
            "(provide helper)\n(define (helper x) x)\n",
        )
        .unwrap();
        let main = dir.join("main.scm");
        let src = "(require \"util.scm\")\n(helper 1)\n";
        std::fs::write(&main, src).unwrap();
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        server.set_document(&path_to_uri(&main), src);
        let diags = next_diagnostics(&mut rx);
        assert!(diags.is_empty(), "require should resolve: {diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prelude_macros_are_not_unknown_functions() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        for src in [
            "(define (f) (while #f 1))",
            "(define g (case-lambda ((a) a) ((a b) b)))",
        ] {
            server.set_document("file:///m.scm", src);
            let diags = next_diagnostics(&mut rx);
            assert!(diags.is_empty(), "{src}: {diags:?}");
        }
    }

    #[test]
    fn macros_do_not_leak_between_compiles() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        server.set_document(
            "file:///a.scm",
            "(define-syntax my-m (syntax-rules () ((_ x) x)))\n(my-m 1)",
        );
        let _ = next_diagnostics(&mut rx);
        // Another document using a macro it never defines: still unknown.
        server.set_document("file:///b.scm", "(define (f) (my-m 1))");
        let diags = next_diagnostics(&mut rx);
        assert!(
            diags
                .iter()
                .any(|d| d["message"].as_str().unwrap().contains("my-m")),
            "my-m must not survive from a.scm: {diags:?}"
        );
    }

    #[test]
    fn included_files_names_are_known() {
        let dir = scratch_dir("include");
        std::fs::write(dir.join("keys.scm"), "(define (my-key-helper) 1)\n").unwrap();
        let init = dir.join("init.scm");
        let src = "(include \"keys.scm\")\n(define (go) (my-key-helper))\n";
        std::fs::write(&init, src).unwrap();
        let (mut server, mut rx) = SteelServer::start(true, &[]);
        server.set_document(&path_to_uri(&init), src);
        let diags = next_diagnostics(&mut rx);
        assert!(
            !diags
                .iter()
                .any(|d| d["message"].as_str().unwrap().contains("my-key-helper")),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_skips_strings_comments_and_shadowed_locals() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let uri = "file:///r.scm";
        let text = "(define x 1)\n(display \"x marks\") ; x here\n(define (f x) x)\n(+ x 1)";
        server.set_document(uri, text);
        let params = |name: &str| json!({"textDocument":{"uri":uri},"position":{"line":0,"character":8},"newName":name});
        let id = server.request("textDocument/rename", params("y")).unwrap();
        let result = response_for(&mut rx, id);
        let edits = result["changes"][uri].as_array().unwrap();
        let lines: Vec<u64> = edits
            .iter()
            .map(|e| e["range"]["start"]["line"].as_u64().unwrap())
            .collect();
        // The define and the use on the last line; not the string, the comment,
        // or `f`'s parameter (which shadows it).
        assert_eq!(lines, vec![0, 3], "{edits:?}");
        // An invalid new name is refused.
        let id = server
            .request("textDocument/rename", params("bad name"))
            .unwrap();
        let result = response_for(&mut rx, id);
        assert!(result["changes"][uri].as_array().unwrap().is_empty());
    }

    #[test]
    fn definition_finds_internal_defines_and_symbols_list_top_level() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let uri = "file:///d.scm";
        let text = "(define (outer)\n  (define (inner y) y)\n  (inner 1))\n(define v 2)";
        server.set_document(uri, text);
        let params = json!({"textDocument":{"uri":uri},"position":{"line":2,"character":4}});
        let id = server.request("textDocument/definition", params).unwrap();
        let loc = response_for(&mut rx, id);
        assert_eq!(loc["range"]["start"], json!({"line": 1, "character": 11}));
        let params = json!({"textDocument":{"uri":uri}});
        let id = server
            .request("textDocument/documentSymbol", params)
            .unwrap();
        let symbols = response_for(&mut rx, id);
        let names: Vec<&str> = symbols
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["outer", "v"]);
        assert_eq!(symbols[0]["kind"], json!(12));
        assert_eq!(symbols[1]["kind"], json!(13));
    }

    #[test]
    fn signature_help_names_the_enclosing_call() {
        let (mut server, mut rx) = SteelServer::start(false, &[]);
        let uri = "file:///s.scm";
        // A documented local function; cursor on its second argument.
        let text = ";; (add a b) — sum two numbers.\n(define (add a b) (+ a b))\n(add 1 ";
        server.set_document(uri, text);
        let params = json!({"textDocument":{"uri":uri},"position":{"line":2,"character":7}});
        let id = server
            .request("textDocument/signatureHelp", params)
            .unwrap();
        let help = response_for(&mut rx, id);
        assert!(
            help["signatures"][0]["label"]
                .as_str()
                .unwrap()
                .contains("add"),
            "{help}"
        );
        assert_eq!(help["activeParameter"], json!(1));
    }

    #[test]
    fn threaded_handle_answers_with_the_ids_it_returns() {
        let (mut lsp, mut rx) = SteelLsp::start(false, &[]);
        lsp.did_open("file:///t.scm", "scheme", 1, "(define foobar 1)\n(foo");
        let id = lsp.completion("file:///t.scm", 1, 4);
        let items = response_for(&mut rx, id);
        assert!(
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["label"] == "foobar"),
            "{items}"
        );
        assert!(lsp.request("textDocument/formatting", json!({})).is_none());
    }
}
