//! Syntax-tree queries, ancestor/child walks, and literal span extraction.

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Parser, Point, Query, QueryCursor, Tree};

use super::faces::Face;
use super::languages::grammar;
use super::{Highlighter, HlSpan};

impl Highlighter {
    /// The current syntax tree (a cheap refcounted copy is published to
    /// Scheme for the synchronous `ts-*` reads).
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    pub fn node_at(&self, byte: usize) -> Vec<(String, usize, usize)> {
        self.tree
            .as_ref()
            .map_or_else(Vec::new, |tree| tree_ancestors(tree, byte))
    }

    /// `None` if the query source won't compile against this grammar, and an
    /// empty vec if it compiles but matches nothing. Node text for query
    /// predicates is read straight from the rope.
    pub fn query_captures(
        &self,
        rope: &Rope,
        query_src: &str,
    ) -> Option<Vec<(String, usize, usize, String)>> {
        let tree = self.tree.as_ref()?;
        let query = Query::new(&self.language, query_src).ok()?;
        let names = query.capture_names();
        let mut cursor = QueryCursor::new();
        let provider = rope_text(rope);
        let mut out = Vec::new();
        let mut matches = cursor.matches(&query, tree.root_node(), provider);
        while let Some(m) = matches.next() {
            for capture in m.captures() {
                let name = names.get(capture.index as usize).copied().unwrap_or("");
                let node = capture.node;
                out.push((
                    name.to_string(),
                    node.start_byte(),
                    node.end_byte(),
                    node.kind().to_string(),
                ));
            }
        }
        Some(out)
    }
}

/// Parse `text` as `language` from scratch, returning the syntax [`Tree`].
/// Checks bundled grammars first and falls back to runtime-installed grammars.
pub fn parse_tree(language: &str, text: &str) -> Option<Tree> {
    let lang = grammar(language)
        .map(|(l, _)| l)
        .or_else(|| crate::grammar::installed(language).map(|(l, _)| l))?;
    let mut parser = Parser::new();
    parser.set_language(&lang.into()).ok()?;
    parser.parse(text, None)
}

/// `(kind, start, end)` of every node containing `byte`, innermost first —
/// the chain behind `(ts-ancestors pos)`.
/// A node's text, chunk by chunk, for tree-sitter queries over a rope
/// (`QueryCursor::matches`'s text provider).
type RopeChunks<'a> = std::iter::Map<ropey::iter::Chunks<'a>, fn(&'a str) -> &'a [u8]>;

pub(super) fn rope_text<'a>(rope: &'a Rope) -> impl Fn(Node) -> RopeChunks<'a> + 'a {
    move |node: Node| {
        rope.byte_slice(node.byte_range())
            .chunks()
            .map(str::as_bytes as fn(&'a str) -> &'a [u8])
    }
}

pub fn tree_ancestors(tree: &Tree, byte: usize) -> Vec<(String, usize, usize)> {
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte);
    let mut chain = Vec::new();
    while let Some(n) = node {
        chain.push((n.kind().to_string(), n.start_byte(), n.end_byte()));
        node = n.parent();
    }
    chain
}

/// The children `(kind, start, end, named)` of the innermost node spanning
/// exactly `[start, end)` — `(ts-children s e)`.
pub fn tree_children(tree: &Tree, start: usize, end: usize) -> Vec<(String, usize, usize, bool)> {
    let mut node = tree.root_node().descendant_for_byte_range(start, end);
    while let Some(n) = node {
        if n.start_byte() == start && n.end_byte() == end {
            let mut cursor = n.walk();
            return n
                .children(&mut cursor)
                .map(|c| {
                    (
                        c.kind().to_string(),
                        c.start_byte(),
                        c.end_byte(),
                        c.is_named(),
                    )
                })
                .collect();
        }
        if n.start_byte() < start || n.end_byte() > end {
            break;
        }
        node = n.parent();
    }
    Vec::new()
}

/// `(start, end)` of every node whose kind is in `kinds`, in document order —
/// `(ts-ranges-of-kinds kinds)`, behind `]m` / `[[` style motions.
pub fn tree_ranges_of_kinds(tree: &Tree, kinds: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let n = cursor.node();
        if kinds.iter().any(|k| k == n.kind()) {
            out.push((n.start_byte(), n.end_byte()));
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    out
}

/// A string literal or comment span extracted from a syntax tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiteralSpan {
    pub start: usize,
    pub end: usize,
    pub comment: bool,
}

/// Every comment span in `tree` overlapping `[start, end)`, outermost only,
/// clamped to `[start, end]` and in document order. Prunes subtrees outside
/// `[start, end)` so visible-region spell checking stays O(visible nodes).
pub fn tree_comment_ranges(tree: &Tree, start: usize, end: usize) -> Vec<(usize, usize)> {
    if start >= end {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let n = cursor.node();
        let n_start = n.start_byte();
        let n_end = n.end_byte();
        if n_end > start && n_start < end {
            if n.kind().contains("comment") && n_start < n_end {
                out.push((n_start.max(start), n_end.min(end)));
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    out
}

/// Every string literal and comment in the tree, outermost only and in
/// document order — the spans the generic sexp reader treats as one unit, so
/// a bracket inside `"(…"` or `// )` never unbalances `forward-sexp`.
pub fn tree_literal_spans(tree: &Tree) -> Vec<LiteralSpan> {
    fn literal(kind: &str) -> Option<bool> {
        if kind.contains("comment") {
            Some(true)
        } else if kind.contains("string")
            || kind.ends_with("char_literal")
            || kind.ends_with("character_literal")
            || kind == "rune_literal"
            || kind == "regex"
            || kind == "regex_literal"
        {
            Some(false)
        } else {
            None
        }
    }
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let n = cursor.node();
        let lit = literal(n.kind()).filter(|_| n.start_byte() < n.end_byte());
        if let Some(comment) = lit {
            out.push(LiteralSpan {
                start: n.start_byte(),
                end: n.end_byte(),
                comment,
            });
        } else if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    out
}

pub(super) fn parse(parser: &mut Parser, rope: &Rope, old_tree: Option<&Tree>) -> Option<Tree> {
    let mut callback = |byte: usize, _: Point| -> &[u8] {
        if byte >= rope.len_bytes() {
            return &[];
        }
        let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - chunk_start..]
    };
    parser.parse_with_options(&mut callback, old_tree, None)
}

pub(super) fn point((row, column): (usize, usize)) -> Point {
    Point::new(row, column)
}

/// Resolve a capture name to a face, using the dotted prefix
/// (`string.special` -> `string`).
pub(super) fn face_for_capture(name: &str) -> Option<Face> {
    // Brackets get their own face so themes can dim structural delimiters
    // without touching other punctuation. Checked before the base-name fallback
    // below, which would otherwise resolve `punctuation.bracket` to `punctuation`.
    if name == "punctuation.bracket" {
        return Some(Face::Bracket);
    }
    let base = name.split('.').next().unwrap_or(name);
    if let Some(face) = Face::from_base(base) {
        return Some(face);
    }
    // Many grammars use capture names that don't share a base with our 10
    // faces — markdown's `text.*`, HTML/CSS `tag`/`attribute`, CSS/YAML/TOML
    // `property`, Lua/R `conditional`/`repeat`, `boolean`, etc. Without aliasing
    // these onto the nearest existing face they render uncolored. Themes already
    // color the target faces, so no new face entries are needed. Names that
    // aren't visible faces (`none`, `spell`, `error`, `embedded`, `_*`) stay
    // unmapped on purpose.
    let alias = match base {
        // markdown block/inline structure
        "text" => match name {
            "text.title" | "text.strong" => Face::Keyword, // headings, bold
            "text.emphasis" => Face::Type,                 // italic
            "text.literal" => Face::String,                // code fences / spans
            "text.uri" => Face::Constant,                  // link / image targets
            "text.reference" => Face::Variable,            // link labels
            "text.danger" | "text.warning" => Face::Keyword, // diagnostics ($(error)/$(warning))
            "text.note" => Face::Comment,                  // informational ($(info))
            _ => return None,
        },
        // The `@markup.*` family (nvim-treesitter's modern markup naming, used by
        // the LaTeX / Typst / Mermaid queries) mirrors the `text.*` mapping above.
        "markup" => {
            if name.starts_with("markup.heading") || name == "markup.strong" {
                Face::Keyword // headings, bold
            } else if name == "markup.italic" {
                Face::Type // italic
            } else if name.starts_with("markup.raw") {
                Face::String // inline code / code blocks
            } else if name == "markup.link.url" || name == "markup.math" {
                Face::Constant // link targets, math content
            } else if name.starts_with("markup.link") {
                Face::Variable // link labels
            } else {
                return None;
            }
        }
        "boolean" => Face::Constant,            // true / false / nil
        "float" => Face::Number,                // float literals (Scala et al.)
        "character" | "escape" => Face::String, // char literals, \n
        "property" | "field" | "parameter" | "attribute" => Face::Variable, // keys, obj.prop, attrs
        // <tag>, if/for, #define, import, throw/catch, `lazy`/`implicit`
        "tag" | "conditional" | "repeat" | "label" | "preproc" | "include" | "exception"
        | "storageclass" => Face::Keyword,
        "constructor" | "namespace" | "module" => Face::Type, // Foo(), modules
        "method" => Face::Function,                           // method calls
        "delimiter" => Face::Punctuation,                     // bare `@delimiter`
        _ => return None,
    };
    Some(alias)
}

/// Flatten possibly-nested capture ranges into contiguous spans tiling
/// `[start, end)`. Query captures are tree nodes, so any two are either disjoint
/// or nested — never partially overlapping — which lets a simple stack sweep
/// pick the innermost (most specific) face at each byte.
pub(super) fn flatten(
    mut captures: Vec<(usize, usize, Face)>,
    start: usize,
    end: usize,
) -> Vec<HlSpan> {
    // Sort by start ascending, then by end descending so that at a shared start
    // the outer (larger) capture is processed before the inner one.
    captures.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));

    let mut spans = Vec::new();
    let mut stack: Vec<(usize, Face)> = Vec::new(); // (end, face), innermost on top
    let mut pos = start;
    let mut i = 0;
    while pos < end {
        while let Some(&(span_end, _)) = stack.last() {
            if span_end <= pos {
                stack.pop();
            } else {
                break;
            }
        }
        while i < captures.len() && captures[i].0 <= pos {
            let (_, span_end, face) = captures[i];
            if span_end > pos {
                stack.push((span_end, face));
            }
            i += 1;
        }

        let next_start = captures.get(i).map_or(end, |c| c.0);
        let top_end = stack.last().map_or(end, |&(span_end, _)| span_end);
        let seg_end = next_start.min(top_end).min(end);
        let face = stack.last().map(|&(_, face)| face);
        if seg_end > pos {
            spans.push(HlSpan {
                range: pos..seg_end,
                face,
            });
            pos = seg_end;
        } else {
            break; // safety: never seen, but guarantees termination
        }
    }
    spans
}
