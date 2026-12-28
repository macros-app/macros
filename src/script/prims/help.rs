//! Introspection primitives: the doc index behind describe-function /
//! apropos, the package-API reference, and the editor version.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use macros_scheme::SchemeValue;

use super::*;

pub(in crate::script) fn register(
    reg: &mut Registrar,
    _ctx: &EngineShared,
    api_cell: &Arc<OnceLock<Vec<ApiEntry>>>,
) {
    reg.section(Section::Help);
    {
        // The doc index: name → (doc, file, line). Steel has no runtime
        // docstrings, so the `;;` block preceding each top-level define IS its
        // documentation; file+line let the picker jump to the implementation.
        // Seeded at startup from the bundled library and grown at runtime as
        // packages load (`index-doc-file`), so built-ins and dynamically loaded
        // packages are searched uniformly. Keyed by name → an UPSERT (a
        // redefinition or a package reload overwrites the entry), so the index
        // stays flat no matter how often a file is reloaded in a session.
        //
        // Powers `(function-doc name)`, `(function-list)`, `(function-source
        // name)` → describe-function / apropos / helm-apropos.
        type DocIndex = HashMap<String, (String, String, usize)>;
        let docs: Arc<RwLock<DocIndex>> = Arc::new(RwLock::new(
            crate::runtime::builtin_docs()
                .iter()
                .map(|e| (e.name.clone(), (e.doc.clone(), e.file.clone(), e.line)))
                .collect(),
        ));

        // `(function-doc name)` → the doc comment from Scheme or Rust
        // primitives/commands, or "".
        let d = docs.clone();
        reg.register_fn("function-doc", move |name: String| -> String {
            if let Some((doc, _, _)) = d.read().unwrap().get(&name)
                && !doc.is_empty()
            {
                return doc.clone();
            }
            rust_doc(&name).unwrap_or("").to_string()
        });

        // `(api-reference category search)` → the package-API reference as
        // text: "" "" for the category index, a category ("sockets",
        // "lib/core") for its signatures and docs, search words to filter. The
        // MCP `api` tool is this.
        let cell = api_cell.clone();
        reg.register_fn(
            "api-reference",
            move |category: String, search: String| -> String {
                render_api(
                    cell.get().map(Vec::as_slice).unwrap_or(&[]),
                    &category,
                    &search,
                )
            },
        );

        // `(api-reference-filtered category search primitives-only limit)` →
        // like `api-reference`, optionally excluding bundled `lib/*` Scheme
        // helpers (`primitives-only`) and capping results to `limit` (0 = no cap).
        let cell = api_cell.clone();
        reg.register_fn(
            "api-reference-filtered",
            move |category: String,
                  search: String,
                  primitives_only: bool,
                  limit: usize|
                  -> String {
                render_api_filtered(
                    cell.get().map(Vec::as_slice).unwrap_or(&[]),
                    &category,
                    &search,
                    primitives_only,
                    (limit > 0).then_some(limit),
                )
            },
        );

        // `(function-list)` → every indexed name, sorted.
        let d = docs.clone();
        reg.register_fn("function-list", move || -> Vec<String> {
            let mut names: Vec<String> = d.read().unwrap().keys().cloned().collect();
            names.sort();
            names
        });

        // `(function-source name)` → `(file line)` (1-based line), or `'()` when
        // the name is unknown or carries no location. The jump action opens
        // `file` at `line`, or falls back to the doc when the file is absent.
        let d = docs.clone();
        reg.register_fn("function-source", move |name: String| -> Vec<SchemeValue> {
            match d.read().unwrap().get(&name) {
                Some((_, file, line)) if !file.is_empty() => vec![
                    SchemeValue::String(file.clone()),
                    SchemeValue::Int(*line as i64),
                ],
                _ => vec![],
            }
        });

        // `(index-doc-file path)` → scrape `path` from disk and merge its
        // documented defines into the index (upsert by name). Called as a package
        // loads so its commented functions/variables become searchable and
        // jumpable. Returns the number of defines indexed (0 if unreadable).
        let d = docs.clone();
        reg.register_fn("index-doc-file", move |path: String| -> usize {
            let expanded = crate::util::expand_tilde(&path);
            let Ok(src) = std::fs::read_to_string(&expanded) else {
                return 0;
            };
            let entries = crate::runtime::scrape_docs(&src, &expanded);
            let n = entries.len();
            let mut idx = d.write().unwrap();
            for e in entries {
                idx.insert(e.name, (e.doc, e.file, e.line));
            }
            n
        });
    }
    {
        // `(macros-version)` → the editor's package version (from Cargo.toml,
        // baked in at compile time). Powers the `version` command.
        reg.register_fn("macros-version", || -> String {
            env!("CARGO_PKG_VERSION").to_string()
        });
        // `(macros-os)` → target operating system name (`"macos"`, `"linux"`,
        // `"windows"`, …), from `std::env::consts::OS`.
        reg.register_fn("macros-os", || -> String {
            std::env::consts::OS.to_string()
        });
    }
}
