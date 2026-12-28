//! Structural indentation, alignment, and syntax-aware bracket matching.

use std::collections::HashMap;

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Parser, QueryCursor, Tree};

use super::languages::{ends_missing, extend_closed};
use super::{Highlighter, IndentKind, rope_text};

/// The quoted token literals a query source captures as `@outdent`: either a
/// lone `"tok" @outdent` or every string of a `[ … ] @outdent` alternation.
pub(super) fn outdent_literals(src: &str) -> Vec<String> {
    let strings = |s: &str| -> Vec<String> {
        s.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    };
    let mut out = Vec::new();
    // Comments can't hide a capture name: drop them first.
    let code: String = src
        .lines()
        .map(|l| l.split(';').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    for (at, _) in code.match_indices("@outdent") {
        let before = code[..at].trim_end();
        if before.ends_with(']') {
            if let Some(open) = before.rfind('[') {
                out.extend(strings(&before[open..]));
            }
        } else if before.ends_with('"')
            && let Some(open) = before[..before.len() - 1].rfind('"')
        {
            out.push(before[open + 1..before.len() - 1].to_string());
        }
    }
    out
}

impl Highlighter {
    /// Whether this grammar carries a structural indent query.
    pub fn has_indent_query(&self) -> bool {
        self.indent.is_some()
    }

    /// the parse tree — so a bracket inside a string or comment isn't a token
    /// and yields `None`. `None` when `byte` isn't on a bracket token or its
    /// partner can't be located. The editor falls back to a text scan.
    pub fn bracket_match(&self, byte: usize) -> Option<usize> {
        let tree = self.tree.as_ref()?;
        let next = byte.checked_add(1)?;
        let node = tree.root_node().descendant_for_byte_range(byte, next)?;
        if node.start_byte() != byte {
            return None;
        }
        let partner = match node.kind() {
            "(" => ")",
            ")" => "(",
            "[" => "]",
            "]" => "[",
            "{" => "}",
            "}" => "{",
            _ => return None,
        };
        let opening = matches!(node.kind(), "(" | "[" | "{");
        let parent = node.parent()?;
        // The pair's other delimiter is a sibling token of the partner kind,
        // walking away from `byte` and counting nesting: a well-formed node has
        // just the one pair, but an ERROR node flattens every bracket it
        // swallowed into one sibling list (`{ … { }` mid-edit), where the
        // nearest partner token is not the match.
        let mut siblings = Vec::new();
        let mut i = 0;
        while let Some(child) = parent.child(i) {
            i += 1;
            siblings.push(child);
        }
        let at = siblings.iter().position(|c| c.start_byte() == byte)?;
        let walk: Box<dyn Iterator<Item = &Node>> = if opening {
            Box::new(siblings[at + 1..].iter())
        } else {
            Box::new(siblings[..at].iter().rev())
        };
        let mut depth = 0usize;
        for child in walk {
            if child.kind() == node.kind() {
                depth += 1;
            } else if child.kind() == partner {
                if depth == 0 {
                    return Some(child.start_byte());
                }
                depth -= 1;
            }
        }
        None
    }

    /// The structural indentation depth, in steps (each step = one `tab_width`),
    /// for a line. `anchor` is a byte sitting on the syntax the line should
    /// follow — for a fresh newline, the previous non-blank byte; for reindent,
    /// the line's own first non-blank byte — and the ancestor chain is walked
    /// from there. `ref_byte` is the line's logical start, against which an
    /// `@indent` scope is tested for being genuinely open. `target_row` is the
    /// line's display row. `outdent_byte`, when set, dedents one step if an
    /// `@outdent` node begins exactly there. Returns `None` when this grammar
    /// carries no indent query, so the caller can fall back.
    ///
    /// Splitting `anchor` from `ref_byte` is what lets a layout language indent
    /// the first line of an as-yet-empty body: anchoring on the header's colon
    /// finds the (still-open) compound statement that a raw position past the
    /// newline would have fallen outside of. `@indent` scopes still open past
    /// `ref_byte` add a step (deduped per start row, so `if x {` doesn't
    /// double-count the `if` and its block); `@extend` scopes add a step purely
    /// by being an open ancestor (no delimiter token needed); an `@outdent`
    /// token on the line removes one.
    pub fn indent_level(
        &self,
        rope: &Rope,
        anchor: usize,
        ref_byte: usize,
        target_row: usize,
        outdent_byte: Option<usize>,
    ) -> Option<usize> {
        self.indent_level_in(
            self.tree.as_ref()?,
            rope,
            anchor,
            ref_byte,
            target_row,
            outdent_byte,
        )
    }

    /// Whether `byte` sits in a stretch the parser gave up on (an `ERROR`
    /// ancestor). There the tree is a flat run of tokens with no block
    /// structure, so [`indent_level`](Self::indent_level) reads 0 however
    /// deeply nested the code is — which is the normal state of a file being
    /// typed top-down in a language whose blocks end in a keyword, since every
    /// enclosing `def`/`if`/`do` is still waiting for its `end`.
    pub fn in_error(&self, byte: usize) -> bool {
        let Some(tree) = self.tree.as_ref() else {
            return false;
        };
        let mut node = tree.root_node().descendant_for_byte_range(byte, byte);
        while let Some(n) = node {
            if n.is_error() {
                return true;
            }
            node = n.parent();
        }
        false
    }

    /// How one line reads on its own, parsed in isolation: `(opens, closes)`.
    /// `opens` — it leaves a scope open for the next line (`def f(x)`,
    /// `if a then`, `foo(`); `closes` — it starts with one of the query's
    /// literal `@outdent` tokens (`end`, `else`, `}`). The line-relative fallback for
    /// [`in_error`](Self::in_error) regions: the previous line's indentation
    /// plus these two bits places a line without needing the enclosing
    /// structure. `None` without an indent query.
    pub fn line_shape(&self, line: &str) -> Option<(bool, bool)> {
        let iq = self.indent.as_ref()?;
        let text = line.trim();
        if text.is_empty() {
            return Some((false, false));
        }
        let mut parser = Parser::new();
        parser.set_language(&self.tree.as_ref()?.language()).ok()?;
        let tree = parser.parse(text, None)?;
        let rope = Rope::from_str(text);
        let opens = self
            .indent_level_in(&tree, &rope, text.len() - 1, text.len(), 1, None)
            .is_some_and(|l| l > 0);
        // By text, not by tree: out of context a lone `end` / `else` lexes as
        // an identifier, so no capture would find it.
        let closes = iq.outdent_tokens.iter().any(|tok| {
            text.strip_prefix(tok.as_str()).is_some_and(|rest| {
                !tok.ends_with(|c: char| c.is_alphanumeric())
                    || !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
            })
        });
        Some((opens, closes))
    }

    /// Whether `word` is one of the indent query's literal `@outdent` tokens.
    pub fn is_outdent_token(&self, word: &str) -> bool {
        self.indent
            .as_ref()
            .is_some_and(|iq| iq.outdent_tokens.iter().any(|t| t == word))
    }

    /// [`indent_level`](Self::indent_level) over an explicit tree.
    fn indent_level_in(
        &self,
        tree: &Tree,
        rope: &Rope,
        anchor: usize,
        ref_byte: usize,
        target_row: usize,
        outdent_byte: Option<usize>,
    ) -> Option<usize> {
        let iq = self.indent.as_ref()?;
        let root = tree.root_node();

        // Bound the query to the enclosing top-level node so cost is one form's
        // worth, not the whole file, on every keystroke.
        let mut scope = root
            .descendant_for_byte_range(anchor, anchor)
            .unwrap_or(root);
        while let Some(parent) = scope.parent() {
            if parent == root {
                break;
            }
            scope = parent;
        }

        let provider = rope_text(rope);
        let mut cursor = QueryCursor::new();
        let mut kinds: HashMap<usize, IndentKind> = HashMap::new();
        let mut outdent_starts: Vec<usize> = Vec::new();
        let mut matches = cursor.matches(&iq.query, scope, provider);
        while let Some(m) = matches.next() {
            for cap in m.captures() {
                let Some(kind) = iq.kinds.get(cap.index as usize).copied().flatten() else {
                    continue;
                };
                if kind == IndentKind::Outdent {
                    // A MISSING terminator is the parser's placeholder for a
                    // block still being typed (`def f` ⏎ gets a zero-width
                    // `end` right at point): it must not dedent the new line.
                    if cap.node.is_missing() {
                        continue;
                    }
                    outdent_starts.push(cap.node.start_byte());
                } else {
                    // Prefer Extend if a node carries both (empty-body case).
                    let slot = kinds.entry(cap.node.id()).or_insert(kind);
                    if kind == IndentKind::Extend {
                        *slot = kind;
                    }
                }
            }
        }

        let mut levels = 0usize;
        let mut used_rows: Vec<usize> = Vec::new();
        let mut node = root.descendant_for_byte_range(anchor, anchor);
        while let Some(n) = node {
            if let Some(kind) = kinds.get(&n.id()).copied() {
                let srow = n.start_position().row;
                // Open past the line's start — or ending right at it on a
                // MISSING closer, the parser's stand-in for one not typed yet
                // (`for x; do` ⏎ at the end of the text).
                let open_past = n.start_byte() < ref_byte
                    && (n.end_byte() > ref_byte || (n.end_byte() == ref_byte && ends_missing(n)));
                let qualifies = match kind {
                    IndentKind::Indent | IndentKind::IndentAlways => srow < target_row && open_past,
                    // An `@extend` scope holds its body open with no closing
                    // delimiter (Python) — but a keyword-terminated one
                    // (`def … end`, `repeat … until`) is over once its
                    // terminator lies behind the line: RET after `end` must
                    // not indent as if still inside.
                    IndentKind::Extend => {
                        srow < target_row && !extend_closed(n, ref_byte, &outdent_starts)
                    }
                    IndentKind::Outdent => false,
                };
                if qualifies && (kind == IndentKind::IndentAlways || !used_rows.contains(&srow)) {
                    levels += 1;
                    used_rows.push(srow);
                }
            }
            node = n.parent();
        }
        if let Some(ob) = outdent_byte
            && levels > 0
            && outdent_starts.contains(&ob)
        {
            levels -= 1;
        }
        Some(levels)
    }

    /// Column-alignment indent (Helix `@align`/`@anchor`): if the line at
    /// `target_row` sits inside an open `@align` node whose paired `@anchor` began
    /// on an earlier row, return the `@anchor`'s start column — so continuation
    /// lines align under a delimiter (e.g. call arguments under the first one)
    /// rather than stepping in by a fixed amount. `None` when no `@align` scope
    /// applies (the caller then uses the step-based [`Self::indent_level`]). The column
    /// is a byte offset within the row — exact for the ASCII/space code this
    /// targets. `anchor`/`ref_byte`/`target_row` mirror [`Self::indent_level`].
    pub fn align_column(
        &self,
        rope: &Rope,
        anchor: usize,
        ref_byte: usize,
        target_row: usize,
    ) -> Option<usize> {
        let iq = self.indent.as_ref()?;
        let (align_idx, anchor_idx) = (iq.align_idx?, iq.anchor_idx?);
        let tree = self.tree.as_ref()?;
        let root = tree.root_node();

        let mut scope = root
            .descendant_for_byte_range(anchor, anchor)
            .unwrap_or(root);
        while let Some(parent) = scope.parent() {
            if parent == root {
                break;
            }
            scope = parent;
        }

        let provider = rope_text(rope);
        // Pair each `@align` node with its match's `@anchor` node.
        let mut anchors: HashMap<usize, Node> = HashMap::new();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&iq.query, scope, provider);
        while let Some(m) = matches.next() {
            let mut align_node = None;
            let mut anchor_node = None;
            for cap in m.captures() {
                if cap.index == align_idx {
                    align_node = Some(cap.node);
                } else if cap.index == anchor_idx {
                    anchor_node = Some(cap.node);
                }
            }
            if let (Some(a), Some(anc)) = (align_node, anchor_node) {
                anchors.entry(a.id()).or_insert(anc);
            }
        }
        if anchors.is_empty() {
            return None;
        }

        // Innermost enclosing `@align` node still open past `ref_byte`, whose
        // anchor began before the target row.
        let mut node = root.descendant_for_byte_range(anchor, anchor);
        while let Some(n) = node {
            if let Some(anc) = anchors.get(&n.id()) {
                let open_past = n.start_byte() < ref_byte && n.end_byte() > ref_byte;
                if n.start_position().row < target_row
                    && open_past
                    && anc.start_position().row < target_row
                {
                    return Some(anc.start_position().column);
                }
            }
            node = n.parent();
        }
        None
    }
}
