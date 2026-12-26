//! Incremental tree-sitter syntax highlighting, language injections,
//! structural auto-indentation, and runtime grammar installation.
//!
//! `highlights` bundles 28+ tree-sitter grammars (including vendored Mermaid
//! and Racket C parsers), highlight/indent/injection queries, and a Helix-style
//! runtime grammar installer (`git clone` + host C/C++ compile + `dlopen`) into
//! a UI-free library crate.
//!
//! # Quick start
//!
//! ```rust
//! use std::path::Path;
//! use highlights::{Face, Highlighter, Rope, language_for_path};
//!
//! let lang = language_for_path(Path::new("main.rs")).unwrap();
//! assert_eq!(lang, "rust");
//!
//! let rope = Rope::from_str("fn main() { let msg = \"hi\"; }\n");
//! let mut hl = Highlighter::for_language(lang).unwrap();
//! hl.set_text(&rope);
//!
//! let spans = hl.spans_in(&rope, 0..rope.len_bytes());
//! assert!(spans.iter().any(|s| s.face == Some(Face::Keyword)));
//! assert!(spans.iter().any(|s| s.face == Some(Face::String)));
//! ```

pub mod grammar;
pub mod highlight;

use std::path::Path;

// Re-export core tree-sitter & rope types so downstream crates don't need
// direct version-matched dependencies just to inspect syntax trees or highlight
// text.
pub use ropey::Rope;
pub use tree_sitter;
pub use tree_sitter::Tree;

// --- Ergonomic top-level re-exports ------------------------------------------

pub use grammar::InstallSpec;
pub use highlight::{
    BUNDLED_LANGUAGES, Edit, Face, Highlighter, HlSpan, LiteralSpan, bundled_extensions,
    language_for_extension, language_for_filename, parse_tree, tree_ancestors, tree_children,
    tree_comment_ranges, tree_literal_spans, tree_ranges_of_kinds,
};

/// Resolve a file path to a bundled or runtime-installed language id by
/// checking its exact filename first (e.g. `dune`, `Makefile`), then its file
/// extension (bundled languages first, then runtime-installed grammars).
pub fn language_for_path(path: &Path) -> Option<&'static str> {
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && let Some(lang) = language_for_filename(name)
    {
        return Some(lang);
    }
    let ext = path.extension().and_then(|e| e.to_str())?;
    language_for_extension(ext).or_else(|| grammar::language_for_extension(ext))
}

/// Common types and functions for working with `highlights`.
pub mod prelude {
    pub use crate::grammar::InstallSpec;
    pub use crate::highlight::{
        BUNDLED_LANGUAGES, Edit, Face, Highlighter, HlSpan, LiteralSpan, language_for_extension,
        language_for_filename,
    };
    pub use crate::{Rope, Tree, language_for_path};
}
