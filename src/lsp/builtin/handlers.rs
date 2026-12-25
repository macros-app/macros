//! LSP request, completion, diagnostics, and navigation handlers for [`SteelServer`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use futures::channel::mpsc::UnboundedSender;
#[cfg(test)]
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use serde_json::{Value, json};
use steel::rvals::SteelVal;
use steel::steel_vm::engine::Engine;

use super::index::*;
use super::{CompileResult, SteelServer};
use crate::jsonrpc;
use crate::lsp::{path_to_uri, uri_to_path};
use crate::sexp;

impl SteelServer {
    /// Build the server (on its own thread — `Engine` is `!Send`).
    ///
    /// `seed_editor_api` distinguishes the two Scheme servers: the `macros-scheme`
    /// server (config / extension code) seeds the whole editor API — the
    /// registered commands plus every name the bundled Scheme library defines —
    /// so editor functions complete and aren't flagged "unknown". The plain
    /// `scheme` server seeds neither: it's a vanilla Steel environment, "just the
    /// interpreter", and references to editor functions are correctly unknown.
    pub(super) fn new(
        seed_editor_api: bool,
        known_globals: &[String],
        tx: UnboundedSender<Value>,
    ) -> Self {
        let mut engine = Engine::new();
        let mut defs = HashMap::new();
        if seed_editor_api {
            for name in known_globals {
                engine.register_value(name, SteelVal::Void);
            }
            // Also seed the names the bundled Scheme library defines (lsp-language,
            // evil-define-key, register-command, …) so user configs that call them
            // aren't flagged "unknown function".
            for name in crate::runtime::defined_names() {
                engine.register_value(&name, SteelVal::Void);
            }
            // …and their docs + source locations, so go-to-definition can jump to
            // the bundled implementation of an editor command referenced by name,
            // and hover can show its doc-comment.
            for d in crate::runtime::builtin_docs() {
                defs.insert(d.name.clone(), (d.doc.clone(), d.file.clone(), d.line));
            }
        }
        let server = Self {
            tx,
            #[cfg(test)]
            next_id: 1,
            docs: HashMap::new(),
            engine,
            defs,
        };
        // textDocumentSync = 1 (full): the editor resends the whole document on
        // every change, which is free in-process and keeps this server simple.
        // `prepareProvider` makes the editor validate a rename target first, so we
        // can decline (in `prepare_rename`) anything not defined in this document.
        let _ = server.tx.unbounded_send(jsonrpc::response(
            0,
            json!({ "capabilities": {
                "textDocumentSync": 1,
                "completionProvider": {},
                "hoverProvider": true,
                "definitionProvider": true,
                "referencesProvider": true,
                "documentSymbolProvider": true,
                "signatureHelpProvider": { "triggerCharacters": [" "] },
                "renameProvider": { "prepareProvider": true }
            } }),
        ));
        server
    }

    /// A server plus its message receiver, run on the caller's thread (tests).
    #[cfg(test)]
    pub(super) fn start(
        seed_editor_api: bool,
        known_globals: &[String],
    ) -> (Self, UnboundedReceiver<Value>) {
        let (tx, rx) = unbounded();
        (Self::new(seed_editor_api, known_globals, tx), rx)
    }

    /// An open document's text (`""` for one we don't have).
    fn doc(&self, uri: &str) -> &str {
        self.docs.get(uri).map_or("", String::as_str)
    }

    /// Store a document's new full text and publish its diagnostics (tests;
    /// the server thread batches these).
    #[cfg(test)]
    pub(super) fn set_document(&mut self, uri: &str, text: &str) {
        self.docs.insert(uri.to_string(), text.to_string());
        self.publish_diagnostics(uri);
    }

    /// Compute and publish diagnostics for an open document.
    pub(super) fn publish_diagnostics(&mut self, uri: &str) {
        let Some(text) = self.docs.get(uri).cloned() else {
            return;
        };
        // Steel resolves the program's path on disk, so a file that doesn't
        // exist yet (a new, unsaved buffer) compiles path-less.
        let path = uri
            .starts_with("file://")
            .then(|| PathBuf::from(uri_to_path(uri)))
            .filter(|p| p.is_file());
        let diagnostics = self.compute_diagnostics(&text, path.as_deref());
        let _ = self.tx.unbounded_send(jsonrpc::notification(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "diagnostics": diagnostics }),
        ));
    }

    /// Queue a response carrying `result` under request `id`.
    fn reply(&self, id: i64, result: Value) {
        let _ = self.tx.unbounded_send(jsonrpc::response(id, result));
    }

    /// A fresh id, for requests made directly on the server (tests).
    #[cfg(test)]
    pub(super) fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Diagnostics in layers: (1) delimiter/string balance (precise spots);
    /// (2) the Steel compiler for structural/semantic errors — trusted files
    /// only (see [`crate::runtime::is_trusted_scheme_path`]), since compiling runs
    /// `defmacro` bodies and so would execute code from any file just opened;
    /// (3) when the file otherwise compiles clean, a conservative
    /// unbound-operator scan over the AST (likely typos — reported as warnings).
    fn compute_diagnostics(&mut self, text: &str, path: Option<&Path>) -> Vec<Value> {
        let balance = steel_diagnostics(text);
        if !balance.is_empty() {
            return balance;
        }
        let trusted = path.is_some_and(crate::runtime::is_trusted_scheme_path);
        let compiled = if trusted {
            self.try_compile(text, path)
        } else {
            CompileResult::Ok
        };
        let mut diagnostics = match compiled {
            CompileResult::Ok => Vec::new(),
            CompileResult::Error(err) => vec![self.steel_error_diagnostic(text, path, &err)],
            // Steel's compiler has panicked on malformed-but-balanced input
            // (`(define)` did before steel-core 0.8.3), which is common while
            // typing. We catch it (see `try_compile`) and report nothing for
            // that transient state rather than crash the editor.
            CompileResult::Panicked => Vec::new(),
        };
        if diagnostics.is_empty() {
            let mut known = self.known_names();
            if let Some(dir) = path.and_then(Path::parent) {
                known.extend(names_in_referenced_files(text, dir));
            }
            let buf = crate::buffer::Buffer::new(text);
            for (name, start, end) in crate::analyze::unbound_operators(text, &known) {
                diagnostics.push(warning(
                    buf.byte_to_position(start),
                    buf.byte_to_position(end),
                    &format!("unknown function: {name}"),
                ));
            }
        }
        diagnostics
    }

    /// Every name the environment knows: special forms, the engine's globals,
    /// and its macros (`while`, `case-lambda`, `define/contract`, `->`, … are
    /// prelude macros, not globals).
    fn known_names(&self) -> HashSet<String> {
        let mut set: HashSet<String> = SPECIAL_FORMS.iter().map(|s| s.to_string()).collect();
        for global in self.engine.readable_globals(0) {
            set.insert(global.resolve().to_string());
        }
        for name in self.engine.in_scope_macros().keys() {
            set.insert(name.resolve().to_string());
        }
        set
    }

    /// Compile `text` for diagnostics only, sandboxed: a compiler panic is caught
    /// (it would otherwise take down the editor, since this runs in-process). The
    /// engine stays usable afterwards. The panic hook is silenced for the call so
    /// half-typed forms don't spam stderr. With a `path`, relative `require`s
    /// resolve against the file's directory.
    ///
    /// The compiler's macro table is restored afterwards: a `define-syntax` in
    /// one document (or a since-deleted one) must not keep expanding in later
    /// compiles of this or any other document.
    fn try_compile(&mut self, text: &str, path: Option<&Path>) -> CompileResult {
        use std::cell::Cell;
        use std::sync::Once;

        thread_local! {
            static SUPPRESS_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
        }
        static INSTALL_HOOK: Once = Once::new();
        INSTALL_HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if !SUPPRESS_PANIC_HOOK.with(Cell::get) {
                    previous(info);
                }
            }));
        });
        struct SuppressGuard(bool);
        impl Drop for SuppressGuard {
            fn drop(&mut self) {
                SUPPRESS_PANIC_HOOK.with(|c| c.set(self.0));
            }
        }

        let macros = self.engine.in_scope_macros().clone();
        let prev = SUPPRESS_PANIC_HOOK.with(|c| c.replace(true));
        let _guard = SuppressGuard(prev);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match path {
            Some(p) => self
                .engine
                .emit_raw_program(text.to_string(), p.to_path_buf()),
            None => self.engine.emit_raw_program_no_path(text.to_string()),
        }));
        drop(_guard);
        *self.engine.in_scope_macros_mut() = macros;
        match outcome {
            Ok(Ok(_)) => CompileResult::Ok,
            Ok(Err(err)) => CompileResult::Error(err),
            Err(_) => CompileResult::Panicked,
        }
    }

    /// Turn a compiler error into an LSP diagnostic, using its span when it
    /// points into this document. An error raised inside a required module
    /// carries that module's span, which would be meaningless offsets here: it
    /// is reported at the top of the file with the module named instead.
    fn steel_error_diagnostic(
        &self,
        text: &str,
        path: Option<&Path>,
        err: &steel::rerrs::SteelErr,
    ) -> Value {
        let message = crate::script::steel_error_string(err);
        let message = message.as_str();
        let buf = crate::buffer::Buffer::new(text);
        let elsewhere = err.span().and_then(|span| {
            let other = self.engine.get_path_for_source_id(&span.source_id?)?;
            (Some(other.as_path()) != path).then_some(other)
        });
        match (err.span(), elsewhere) {
            (_, Some(other)) => diagnostic(
                (0, 0),
                (0, 1),
                &format!("in {}: {message}", other.display()),
            ),
            (Some(span), None) if (span.end as usize) <= text.len() => diagnostic(
                buf.byte_to_position(span.start as usize),
                buf.byte_to_position(span.end as usize),
                message,
            ),
            _ => diagnostic((0, 0), (0, 1), message),
        }
    }

    /// Completion candidates: the file's own identifiers, every binding and
    /// macro the engine knows, special forms, and names defined by referenced
    /// files — filtered by the prefix at point, with bindings in scope at the
    /// cursor ranked first.
    #[cfg(test)]
    #[cfg(test)]
    pub(super) fn complete(&self, text: &str, line: usize, character: usize) -> Vec<Value> {
        self.complete_in(text, None, line, character)
    }

    fn complete_in(
        &self,
        text: &str,
        dir: Option<&Path>,
        line: usize,
        character: usize,
    ) -> Vec<Value> {
        let prefix = prefix_at(text, line, character);
        let in_scope =
            crate::analyze::bindings_in_scope_at(text, lsp_to_byte(text, line, character));

        let mut candidates: HashSet<String> = collect_identifiers(text);
        candidates.extend(self.known_names());
        candidates.extend(in_scope.iter().cloned());
        if let Some(dir) = dir {
            candidates.extend(names_in_referenced_files(text, dir));
        }
        let functions: HashSet<String> = definitions(text)
            .into_iter()
            .filter(|d| d.function)
            .map(|d| d.name)
            .collect();

        let matching = |want_local: bool| {
            let mut v: Vec<String> = candidates
                .iter()
                .filter(|c| {
                    in_scope.contains(*c) == want_local && *c != &prefix && c.starts_with(&prefix)
                })
                .cloned()
                .collect();
            v.sort();
            v
        };
        // In-scope locals first, then everything else.
        matching(true)
            .into_iter()
            .chain(matching(false))
            // Generous cap: a large single namespace (e.g. the ~180 `magit-*`
            // defines) must not crowd stdlib bindings like `map` out of the
            // results. The completion popup limits its own visible rows.
            .take(500)
            .map(|c| {
                // LSP kinds: 14 keyword (special forms), 3 function, 6 variable.
                let kind = if SPECIAL_FORMS.contains(&c.as_str()) {
                    json!(14)
                } else if functions.contains(&c) {
                    json!(3)
                } else if in_scope.contains(&c) {
                    json!(6)
                } else {
                    Value::Null
                };
                json!({ "label": c, "insertText": c, "kind": kind })
            })
            .collect()
    }

    /// Answer a completion request.
    pub(super) fn completion_request(&mut self, id: i64, uri: &str, line: usize, character: usize) {
        let dir = uri
            .starts_with("file://")
            .then(|| PathBuf::from(uri_to_path(uri)))
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let items = self.complete_in(self.doc(uri), dir.as_deref(), line, character);
        self.reply(id, json!(items));
    }

    /// Answer one of [`REQUEST_METHODS`] under `id` (`null` when it doesn't
    /// apply).
    pub(super) fn handle_request(&mut self, id: i64, method: &str, params: &Value) {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        if method == "textDocument/documentSymbol" {
            let result = self.document_symbols(uri);
            self.reply(id, result);
            return;
        }
        let (Some(line), Some(character)) = (
            params["position"]["line"].as_u64().map(|v| v as usize),
            params["position"]["character"].as_u64().map(|v| v as usize),
        ) else {
            self.reply(id, Value::Null);
            return;
        };
        let result = match method {
            // declaration/type/impl all collapse to "the definition" here.
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/typeDefinition"
            | "textDocument/implementation" => self.definition(uri, line, character),
            "textDocument/references" => self.references(uri, line, character),
            "textDocument/hover" => self.hover(uri, line, character),
            "textDocument/signatureHelp" => self.signature_help(uri, line, character),
            "textDocument/prepareRename" => self.prepare_rename(uri, line, character),
            "textDocument/rename" => {
                let new_name = params["newName"].as_str().unwrap_or_default();
                self.rename(uri, line, character, new_name)
            }
            _ => Value::Null,
        };
        self.reply(id, result);
    }

    /// Go-to-definition: prefer a definition in the open document (so a config's
    /// own `define`/`define-command` and any overrides win), then the bundled doc
    /// index. A `'name` reference resolves like a bare one — the quote is a word
    /// boundary. A single `Location`, or `null` when unresolved.
    fn definition(&self, uri: &str, line: usize, character: usize) -> Value {
        let text = self.doc(uri);
        symbol_at(text, line, character)
            .and_then(|sym| self.locate_definition(text, uri, &sym))
            .unwrap_or(Value::Null)
    }

    fn locate_definition(&self, text: &str, uri: &str, sym: &str) -> Option<Value> {
        // 1) A definition in the open document (the user's own, or an override),
        // at any depth; a top-level one wins over an internal one.
        let defs = definitions(text);
        if let Some(d) = defs
            .iter()
            .find(|d| d.name == sym && d.top_level)
            .or_else(|| defs.iter().find(|d| d.name == sym))
        {
            return Some(range_location(text, uri, d.start, d.end));
        }
        // 2) The bundled library — only when its source is present on disk (a
        // checkout); an installed binary has no on-disk sources, so we decline.
        if let Some((_, file, ln)) = self.defs.get(sym)
            && Path::new(file).exists()
        {
            let uri = path_to_uri(Path::new(file));
            return Some(location_json(&uri, ln.saturating_sub(1), 0, sym));
        }
        None
    }

    /// Hover: the doc-comment for the symbol at point — the open document's own
    /// `;;` comment block if it defines the symbol, else the bundled editor-API
    /// doc, else the Steel environment's own docstring. `null` when nothing is
    /// documented.
    fn hover(&self, uri: &str, line: usize, character: usize) -> Value {
        let text = self.doc(uri);
        symbol_at(text, line, character)
            .and_then(|sym| self.doc_for(text, &sym))
            .map(|doc| json!({ "contents": { "kind": "plaintext", "value": doc } }))
            .unwrap_or(Value::Null)
    }

    fn doc_for(&self, text: &str, sym: &str) -> Option<String> {
        // The open document's own definition wins (so a config documents itself),
        // scraped by the same rules as the bundled library.
        let in_file = crate::runtime::scrape_docs(text, "")
            .into_iter()
            .find(|e| e.name == sym && !e.doc.is_empty())
            .map(|e| e.doc);
        in_file
            .or_else(|| {
                self.defs
                    .get(sym)
                    .map(|(doc, _, _)| doc.clone())
                    .filter(|d| !d.is_empty())
            })
            .or_else(|| {
                self.engine
                    .get_doc_for_identifier(sym)
                    .filter(|d| !d.trim().is_empty())
            })
    }

    /// Signature help: the first line of the documentation of the function
    /// whose arguments the cursor is in (by Steel's `@doc` convention that line
    /// is the call signature), with the argument index as `activeParameter`.
    fn signature_help(&self, uri: &str, line: usize, character: usize) -> Value {
        let text = self.doc(uri);
        let before = &text[..lsp_to_byte(text, line, character).min(text.len())];
        let parsed = sexp::parse(before);
        let Some(op) = sexp::enclosing_operator_in(before, &parsed) else {
            return Value::Null;
        };
        let Some(doc) = self.doc_for(text, op) else {
            return Value::Null;
        };
        let label = doc
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(op)
            .to_string();
        json!({
            "signatures": [{ "label": label, "documentation": doc }],
            "activeSignature": 0,
            "activeParameter": active_argument_in(before, &parsed),
        })
    }

    /// Document symbols: the top-level definitions, as `SymbolInformation`.
    fn document_symbols(&self, uri: &str) -> Value {
        let text = self.doc(uri);
        let buf = crate::buffer::Buffer::new(text);
        let symbols: Vec<Value> = definitions(text)
            .into_iter()
            .filter(|d| d.top_level)
            .map(|d| {
                // LSP SymbolKind: 12 function, 13 variable, 23 struct, 25 macro
                // (operator — the closest fit).
                let kind = match d.head.as_str() {
                    "struct" | "define-struct" | "define-record-type" => 23,
                    "define-syntax" => 25,
                    _ if d.function => 12,
                    _ => 13,
                };
                json!({
                    "name": d.name,
                    "kind": kind,
                    "location": range_location_in(&buf, uri, d.start, d.end),
                })
            })
            .collect();
        json!(symbols)
    }

    /// References to the symbol at point within the open document: reader-aware
    /// (never inside strings or comments; quoted `'name` references count) and
    /// scope-checked (a local binding of the same name shadows a top-level one).
    /// Cross-file references aren't tracked.
    fn references(&self, uri: &str, line: usize, character: usize) -> Value {
        let text = self.doc(uri);
        let locs: Vec<Value> = symbol_at(text, line, character)
            .map(|sym| {
                let parsed = sexp::parse(text);
                let defs = definitions_in(text, &parsed);
                let buf = crate::buffer::Buffer::new(text);
                scoped_occurrences_in(text, &parsed, &defs, &sym)
                    .into_iter()
                    .map(|(s, e)| range_location_in(&buf, uri, s, e))
                    .collect()
            })
            .unwrap_or_default();
        json!(locs)
    }

    /// prepareRename: allow renaming only a symbol **defined in this document**
    /// (so a config renames its own commands, never a bundled or external one we
    /// can't fully update). The token's range, or `null` to decline.
    fn prepare_rename(&self, uri: &str, line: usize, character: usize) -> Value {
        let text = self.doc(uri);
        symbol_at_span(text, line, character)
            .filter(|(sym, _, _)| defined_in_doc(text, sym))
            .map(|(_, s, e)| {
                json!({
                    "start": { "line": line, "character": s },
                    "end": { "line": line, "character": e }
                })
            })
            .unwrap_or(Value::Null)
    }

    /// rename: a `WorkspaceEdit` replacing the symbol's scoped references (see
    /// [`Self::references`]) within this document. Only for symbols it defines —
    /// `prepare_rename` already gated that, and this re-checks so a direct rename
    /// can't escape the guard — and only to a valid identifier.
    fn rename(&self, uri: &str, line: usize, character: usize, new_name: &str) -> Value {
        let text = self.doc(uri);
        let mut edits: Vec<Value> = Vec::new();
        if let Some(sym) = symbol_at(text, line, character)
            && valid_identifier(new_name)
        {
            let parsed = sexp::parse(text);
            let defs = definitions_in(text, &parsed);
            if defs.iter().any(|d| d.name == sym) {
                let buf = crate::buffer::Buffer::new(text);
                for (s, e) in scoped_occurrences_in(text, &parsed, &defs, &sym) {
                    let (sl, sc) = buf.byte_to_position(s);
                    let (el, ec) = buf.byte_to_position(e);
                    edits.push(json!({
                        "range": {
                            "start": { "line": sl, "character": sc },
                            "end": { "line": el, "character": ec }
                        },
                        "newText": new_name
                    }));
                }
            }
        }
        let mut changes = serde_json::Map::new();
        changes.insert(uri.to_string(), Value::Array(edits));
        json!({ "changes": changes })
    }
}
