//! The Scheme primitives, one module per API category ([`super::Section`]).
//! Each module's `register` files its functions under its section(s);
//! `build_engine` (registry.rs) calls [`register_all`].

use std::sync::{Arc, OnceLock};

use super::convert::*;
use super::registry::*;
use super::*;
// `motions` shares the regex cache.
#[cfg(test)]
pub(super) use regexp::re_search_forward_in;
use regexp::regex;

/// Register a Steel primitive that enqueues a command onto `queue`, supporting
/// any arity without repeating `{ let q = queue.clone(); reg.register_fn(...) }`.
/// Naming it `register_cmd!` preserves automatic doc-comment scraping in `api.rs`.
macro_rules! register_cmd {
    ($reg:expr, $queue:expr, $name:expr, ($($args:tt)*) => $body:expr) => {{
        let q = ($queue).clone();
        ($reg).register_fn($name, move |$($args)*| {
            q.push($body);
        });
    }};
}

/// Register a parameterized snapshot reader (`($snap) => Ret { ... }` or
/// `($snap, arg: T, ...) -> Ret { ... }`), eliminating `{ let shared = snapshot.clone(); ... }`.
macro_rules! register_read {
    ($reg:expr, $snapshot:expr, $name:expr, ($snap:ident $(, $($args:tt)*)?) -> $ret:ty $body:block) => {{
        let shared = ($snapshot).clone();
        ($reg).register_fn($name, move |$($($args)*)?| -> $ret {
            let $snap = shared.load();
            $body
        });
    }};
}

/// Register an async-ID-allocating command primitive (`ids.next()` → `id as usize`).
macro_rules! register_id_cmd {
    ($reg:expr, $queue:expr, $ids:expr, $name:expr, ($id:ident $(, $($args:tt)*)?) => $body:expr) => {{
        let q = ($queue).clone();
        let ids = ($ids).clone();
        ($reg).register_fn($name, move |$($($args)*)?| -> usize {
            let $id = ids.next();
            q.push($body);
            $id as usize
        });
    }};
}

/// Single source of truth for all `src/script/prims/*.rs` modules: generates
/// `pub(super) mod ...`, [`PRIMS_DOC_SOURCES`] (for `api.rs` doc scraping),
/// and [`register_all`] (for `registry.rs`).
macro_rules! prims_modules {
    (
        extra: [$($extra:ident),* $(,)?],
        standard: [$($name:ident),* $(,)?]
    ) => {
        $(pub(super) mod $extra;)*
        $(pub(super) mod $name;)*

        /// `(relative_path, source)` pairs for every `script/prims/*.rs` module.
        pub(in crate::script) const PRIMS_DOC_SOURCES: &[(&str, &str)] = &[
            $((concat!("script/prims/", stringify!($extra), ".rs"), include_str!(concat!(stringify!($extra), ".rs"))),)*
            $((concat!("script/prims/", stringify!($name), ".rs"), include_str!(concat!(stringify!($name), ".rs"))),)*
        ];

        /// Register every primitive module into `reg`.
        pub(in crate::script) fn register_all(
            reg: &mut Registrar,
            shared: &EngineShared,
            api_cell: &Arc<OnceLock<Vec<ApiEntry>>>,
        ) {
            help::register(reg, shared, api_cell);
            $($name::register(reg, shared);)*
        }
    };
}

prims_modules! {
    extra: [help],
    standard: [
        editing,
        grid,
        hexbuf,
        prose,
        prompts,
        keymaps,
        languages,
        faces,
        text,
        plotting,
        spell,
        modal,
        tree_sitter,
        lsp,
        options,
        buffers,
        decorations,
        files,
        hooks,
        special_buffers,
        ui,
        overlays,
        time,
        search,
        git,
        process,
        dap,
        http,
        crypto,
        sockets,
        sqlite,
        anvil,
        buffer_reads,
        markers,
        motions,
        regexp,
        session,
        multiplexer,
    ]
}
