use std::ops::Range;

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Parser, Query, QueryCursor, Tree};

/// The vendored Mermaid grammar (`grammars/tree-sitter-mermaid`), compiled from
/// C by build.rs. No crate exposes Mermaid against tree-sitter 0.26+, so we link
/// its generated `tree_sitter_mermaid()` and wrap it as a `LanguageFn`, matching
/// the `LANGUAGE` const every other grammar crate provides.
mod faces;
mod indent;
mod injection;
mod languages;
mod tree;

pub use faces::Face;
pub use languages::{
    BUNDLED_LANGUAGES, bundled_extensions, language_for_extension, language_for_filename,
};
pub use tree::{
    LiteralSpan, parse_tree, tree_ancestors, tree_children, tree_comment_ranges,
    tree_literal_spans, tree_ranges_of_kinds,
};

use indent::outdent_literals;
use injection::Injection;
#[cfg(test)]
use languages::{build_indent, grammar, indent_query, injection_lang_id};
#[cfg(test)]
use tree::face_for_capture;
use tree::{flatten, parse, point, rope_text};

/// A contiguous run of source bytes and the face (if any) to draw it with.
pub struct HlSpan {
    pub range: Range<usize>,
    pub face: Option<Face>,
}

/// The byte and point deltas of a single edit, for incremental reparsing.
/// Points are `(row, byte-column)` pairs, as tree-sitter expects.
pub struct Edit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: (usize, usize),
    pub old_end_point: (usize, usize),
    pub new_end_point: (usize, usize),
}

/// A tree-sitter highlighter that keeps a persistent parse tree.
///
/// Parsing reads directly from the rope in chunks (no whole-buffer string copy)
/// and reuses the previous tree, so an edit reparses incrementally. Highlight
/// spans aren't cached: [`spans_in`](Self::spans_in) runs the query over just a
/// byte range on demand, so the painter asks only for the visible region.
pub struct Highlighter {
    parser: Parser,
    query: Query,
    tree: Option<Tree>,
    /// The grammar, kept so scripts can compile ad-hoc queries against it
    /// (`query_captures`) without us re-resolving the language.
    language: Language,
    /// Maps a query capture index to a face index (`None` if unrecognized).
    capture_faces: Vec<Option<Face>>,
    /// Language injection (e.g. fenced code blocks in markdown): a query that
    /// finds `(language, content)` regions, plus a lazily-built, per-language
    /// cache of sub-highlighters that color those regions and a per-block span
    /// cache (keyed by block content) so paints don't reparse. `None` for grammars
    /// that don't inject. Interior-mutable so it can warm during `spans_in`.
    injection: Option<Injection>,
    /// Structural auto-indent query (the `@indent`/`@outdent`/`@extend` captures
    /// of a tree-sitter `indents.scm`). `None` for grammars with no indent query;
    /// the editor then falls back to copying the previous line's indentation.
    indent: Option<IndentQuery>,
}

/// What an indent-query capture says about a node.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IndentKind {
    /// Indent the lines inside this node (a brace block, a bracketed list). Only
    /// counts while the node is genuinely open past the reference point.
    Indent,
    /// Like [`Indent`] but exempt from the same-row dedup — two `@indent.always`
    /// nodes opening on one line each add a level.
    IndentAlways,
    /// A closing token (`}`, `)`, `end`) whose own line dedents one level.
    Outdent,
    /// Indent lines that follow this node even when its body is still empty —
    /// for layout languages where the block (`if x:` … ) has no delimiter token,
    /// so [`Indent`]'s "open past the point" test can't fire on the first line.
    Extend,
}

/// A compiled indent query plus the indent kind of each capture index.
struct IndentQuery {
    query: Query,
    kinds: Vec<Option<IndentKind>>,
    /// Capture indices for `@align` (a node whose continuation lines align to a
    /// column) and its paired `@anchor` (the node whose column they align to).
    /// Helix-style column alignment — `None` when the query uses neither.
    align_idx: Option<u32>,
    anchor_idx: Option<u32>,
    /// The literal tokens the query marks `@outdent` (`}`, `end`, `else`), for
    /// recognizing a dedenting line by its text where the tree can't (see
    /// [`Highlighter::line_shape`]).
    outdent_tokens: Vec<String>,
}

impl Highlighter {
    /// Full parse from scratch — used on initial load and after undo, where the
    /// edit deltas aren't tracked.
    pub fn set_text(&mut self, rope: &Rope) {
        self.tree = parse(&mut self.parser, rope, None);
        if let Some(inj) = &self.injection {
            inj.prune_spans();
        }
    }

    /// Apply an edit to the current tree. Call this (with the pre-edit byte/point
    /// positions) before `reparse`.
    pub fn apply_edit(&mut self, edit: &Edit) {
        if let Some(tree) = self.tree.as_mut() {
            tree.edit(&InputEdit {
                start_byte: edit.start_byte,
                old_end_byte: edit.old_end_byte,
                new_end_byte: edit.new_end_byte,
                start_position: point(edit.start_point),
                old_end_position: point(edit.old_end_point),
                new_end_position: point(edit.new_end_point),
            });
        }
    }

    /// Incrementally reparse, reusing the edited tree.
    pub fn reparse(&mut self, rope: &Rope) {
        self.tree = parse(&mut self.parser, rope, self.tree.as_ref());
        if let Some(inj) = &self.injection {
            inj.prune_spans();
        }
    }

    /// Highlight spans tiling `range`, computed on demand by querying just that
    /// byte range of the current tree. Reading node text for query predicates
    /// goes straight to the rope.
    pub fn spans_in(&self, rope: &Rope, range: Range<usize>) -> Vec<HlSpan> {
        let Some(tree) = self.tree.as_ref() else {
            return Vec::new();
        };
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());

        let provider = rope_text(rope);
        let mut captures: Vec<(usize, usize, Face)> = Vec::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), provider);
        while let Some(m) = matches.next() {
            for capture in m.captures() {
                if let Some(face) = self
                    .capture_faces
                    .get(capture.index as usize)
                    .copied()
                    .flatten()
                {
                    let node_range = capture.node.byte_range();
                    let start = node_range.start.max(range.start);
                    let end = node_range.end.min(range.end);
                    if end > start {
                        captures.push((start, end, face));
                    }
                }
            }
        }
        // Injected sub-language spans (e.g. a ```rust block). They nest inside
        // the markdown `text.literal` span covering the block, so `flatten`'s
        // innermost-wins sweep makes them take precedence over the base face.
        self.append_injected_spans(rope, &range, &mut captures);
        flatten(captures, range.start, range.end)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
