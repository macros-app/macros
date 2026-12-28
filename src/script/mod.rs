//! The Steel scripting layer, split by concern:
//!   * [`commands`] — the [`EditorCommand`] queue vocabulary and its payloads.
//!   * [`state`] — shared editor state published to the engine thread
//!     (snapshots, markers, options).
//!   * [`engine`] — the [`ScriptEngine`] handle and its dedicated thread.
//!   * [`registry`] — `build_engine`, the [`Registrar`] and its helpers.
//!   * [`prims`] — the registered Scheme primitives, one module per category.
//!   * [`convert`] — SteelVal parsing/formatting helpers.
//!   * [`api`] — the package-API reference (categories, types, docs).

mod api;
mod commands;
mod convert;
mod engine;
mod prims;
mod registry;
mod state;

pub(crate) use api::{
    ApiEntry, Section, render as render_api, render_filtered as render_api_filtered, rust_doc,
};
pub use commands::*;
pub(crate) use convert::{format_value, steel_error_string, steel_quote};
pub use engine::*;
#[cfg(test)]
use prims::re_search_forward_in;
pub(crate) use registry::{Registrar, snap_byte};
pub use state::*;

#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod shell_grep_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wdired_tests;
