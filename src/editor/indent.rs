//! Structural & electric indentation, bracket matching, and line shifting for [`Editor`].

use std::ops::Range;

use gpui::Context;

use super::*;

/// Format `columns` of leading indentation as tabs + remainder spaces when
/// `use_tabs` is true (Emacs `indent-tabs-mode`), or plain spaces otherwise.
pub(super) fn indent_string(columns: usize, tab_width: usize, use_tabs: bool) -> String {
    if !use_tabs || tab_width == 0 {
        return " ".repeat(columns);
    }
    let tabs = columns / tab_width;
    let spaces = columns % tab_width;
    let mut out = String::with_capacity(tabs + spaces);
    for _ in 0..tabs {
        out.push('\t');
    }
    for _ in 0..spaces {
        out.push(' ');
    }
    out
}

impl Editor {
    /// Whether the active buffer indents with literal tabs (`indent-tabs-mode[:<mode>]`).
    pub(super) fn use_tabs(&self, cx: &Context<Self>) -> bool {
        let lang = self.active_language();
        let mode = lang.as_deref().unwrap_or_else(|| self.active.modes.major());
        cx.global::<crate::settings::Settings>()
            .indent_tabs_mode_for(Some(mode))
    }

    pub(super) fn newline(&mut self, cx: &mut Context<Self>) {
        if self.has_extra_cursors() {
            // Multi-cursor RET stays a plain split; per-cursor reindent would
            // need each cursor's own structural context.
            self.multi_insert("\n", cx);
            return;
        }
        if !cx.global::<crate::settings::Settings>().electric_indent() {
            self.insert_text("\n", cx);
            return;
        }
        let p = self.active.selected_range.start;

        // Lisp: dedicated paren-aligning indenter (column alignment, which the
        // step-based tree-sitter model can't express).
        let use_tabs = self.use_tabs(cx);
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        if self
            .active_language()
            .as_deref()
            .is_some_and(is_lisp_language)
        {
            let step = self.structural_indent_width(cx);
            // Inside a multi-line string the new line is string content: no
            // indentation is added to it.
            let clojure = self
                .active_language()
                .as_deref()
                .is_some_and(is_clojure_language);
            let indent = self
                .lisp_indent_context(p)
                .map(|text| {
                    indent_string(
                        lisp_indent_for_dialect(&text, step, &self.lisp_indent_rules, clojure),
                        tab,
                        use_tabs,
                    )
                })
                .unwrap_or_default();
            self.insert_text(&format!("\n{indent}"), cx);
            return;
        }

        // Tree-sitter structural indent, when the grammar carries an indent query.
        // `tab` is the literal-tab display width; `step` is the columns added per
        // structural level (per-language — e.g. OCaml is 2 regardless of a user's
        // tab-width, matching ocamlformat).
        let step = self.structural_indent_width(cx);
        let target_row = self.active.buffer.byte_to_position(p).0 + 1;
        let anchor = self.prev_nonspace(p);
        // Column alignment (`@align`/`@anchor`) wins over the step model when a
        // query defines it — continuation lines align under a delimiter (e.g. call
        // arguments under the first one) rather than stepping in a fixed amount.
        if let Some(col) = self.tree_align(anchor, p, target_row) {
            self.insert_text(&format!("\n{}", indent_string(col, tab, use_tabs)), cx);
            return;
        }
        if let Some(level) = self.tree_indent(anchor, p, target_row, Some(p)) {
            // Cursor sitting just before a closing bracket: open a body line and
            // push the closer down to its own (dedented) line.
            let next = self
                .active
                .buffer
                .slice_to_string(p..self.active.buffer.next_grapheme(p));
            if matches!(next.as_str(), "}" | ")" | "]")
                && let Some(body) = self.tree_indent(anchor, p, target_row, None)
                && body > level
            {
                let first = indent_string(body * step, tab, use_tabs);
                let second = indent_string(level * step, tab, use_tabs);
                self.edit(
                    self.active.selected_range.clone(),
                    &format!("\n{first}\n{second}"),
                );
                self.collapse_to(p + 1 + first.len());
                self.ensure_cursor_visible();
                cx.notify();
                return;
            }
            // Structural indent. Two cases where the tree's absolute depth
            // can't be taken at face value:
            //  - The parse is broken somewhere (the normal state mid-edit, and
            //    permanent while typing top-down a language whose blocks end
            //    in a keyword). Depths are then only meaningful relative to
            //    each other, so offset the current line's real indentation by
            //    the tree's depth CHANGE between it and the new line. When the
            //    tree sees no change at all (`flat`), the line-reading
            //    fallback below gets to decide.
            //  - A clean parse that still couldn't place us (`match … with`
            //    before its first arm exists) reads 0: a plain RET must never
            //    fall to column 0 from an indented line, so inherit its indent.
            let cur = self.line_leading_width(p, tab);
            let mut indent = level * step;
            let mut flat = false;
            let own = self
                .parse_broken()
                .then(|| self.line_tree_level(target_row - 1))
                .flatten();
            if let Some(own) = own {
                indent = (cur + level * step).saturating_sub(own * step);
                flat = level == own && self.parse_gave_up(anchor);
            } else if self.parse_broken() {
                // RET on a blank line of a broken parse: there is no line to
                // measure the change against, and the column it already sits
                // at came from the line above — keep it.
                indent = indent.max(cur);
            } else if level == 0 && cur > 0 {
                indent = cur;
            }
            // Just after an opening bracket, the body goes one step past the
            // opener's line. The tree normally says so already, but not while the
            // bracket is still unclosed (typing fresh JSON without electric-pair):
            // the parse is an error node the query can't place, so the result
            // above would leave the body flush with the opener.
            if matches!(
                self.active
                    .buffer
                    .slice_to_string(anchor..self.active.buffer.next_grapheme(anchor))
                    .as_str(),
                "{" | "[" | "("
            ) {
                indent = indent.max(self.line_leading_width(anchor, tab) + step);
            }
            // Trailing-token rules (the token-level layer): a line ending in an
            // `indent-after` token (OCaml `->`) opens a body one step past the
            // current line — the tree can't distinguish a dangling `->` from a
            // satisfied one. A line ending in an `align-after` token (`in`/`with`)
            // keeps the next line at the current column. `max`/exact-set so they
            // compose with the structural result instead of double-counting.
            let lang = self.active_language();
            let (indent_after, align_after) = {
                let s = cx.global::<crate::settings::Settings>();
                (
                    s.indent_after(lang.as_deref()),
                    s.align_after(lang.as_deref()),
                )
            };
            if let Some(tok) = self.trailing_token(p) {
                indent = apply_trailing_rule(indent, cur, step, &tok, &indent_after, &align_after);
            }
            // Where the parser gave up (a file typed top-down, its outer
            // `def`/`if`/`do` blocks not yet closed), the tree has no nesting
            // to offer and the result above is just the current column. Read
            // the line on its own instead: one that opens a block puts the next
            // line a step past it.
            let before = self
                .active
                .buffer
                .slice_to_string(self.active.buffer.line_range_at(p).start..p);
            if self.line_opens_block(&before, flat, &indent_after) {
                indent = indent.max(cur + step);
            }
            self.insert_text(&format!("\n{}", indent_string(indent, tab, use_tabs)), cx);
            return;
        }

        // Fallback (no indent query): copy the current line's leading whitespace
        // up to point, so splitting inside the indentation never adds extra.
        let line = self.active.buffer.line_range_at(p);
        let before = self.active.buffer.slice_to_string(line.start..p);
        let indent: String = before
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        // A code language with no indent query (TOML, SQL, PowerShell, …)
        // still gets the one rule every bracketed syntax shares: RET after an
        // opening bracket indents the body a step, and pushes a closer sitting
        // right at point down to its own line at the opener's indent.
        if self.bracket_indent_fallback() && before.trim_end().ends_with(['{', '[', '(']) {
            let body = format!("{indent}{}", indent_string(step, tab, use_tabs));
            let next = self
                .active
                .buffer
                .slice_to_string(p..self.active.buffer.next_grapheme(p));
            if matches!(next.as_str(), "}" | ")" | "]") {
                self.edit(
                    self.active.selected_range.clone(),
                    &format!("\n{body}\n{indent}"),
                );
                self.collapse_to(p + 1 + body.len());
                self.ensure_cursor_visible();
                cx.notify();
            } else {
                self.insert_text(&format!("\n{body}"), cx);
            }
            return;
        }
        self.insert_text(&format!("\n{indent}"), cx);
    }

    /// Whether the copy-previous-line fallback may add bracket indentation:
    /// the buffer has a grammar (it is code, not plain text) and is not prose
    /// markup, where a line ending in `(` or `[` is just a sentence wrapping.
    pub(super) fn bracket_indent_fallback(&self) -> bool {
        self.active.highlighter.is_some()
            && self
                .active_language()
                .as_deref()
                .is_some_and(|l| !matches!(l, "markdown" | "org" | "latex"))
    }

    /// The structural indent depth (in `tab_width` steps) for a line, via the
    /// active buffer's tree-sitter indent query. `anchor` is the byte whose
    /// syntax the line follows (previous non-blank for a newline, the line's own
    /// first non-blank for reindent); `ref_byte` is the line's logical start.
    /// `None` when there is no highlighter or no indent query for the language.
    /// See [`highlights::highlight::Highlighter::indent_level`].
    pub(super) fn tree_indent(
        &self,
        anchor: usize,
        ref_byte: usize,
        target_row: usize,
        outdent_byte: Option<usize>,
    ) -> Option<usize> {
        self.active.highlighter.as_ref()?.indent_level(
            self.active.buffer.rope(),
            anchor,
            ref_byte,
            target_row,
            outdent_byte,
        )
    }

    /// Column-alignment indent for the target line (tree-sitter `@align`/`@anchor`),
    /// in spaces. `None` when no `@align` scope applies. See
    /// [`highlights::highlight::Highlighter::align_column`].
    pub(super) fn tree_align(
        &self,
        anchor: usize,
        ref_byte: usize,
        target_row: usize,
    ) -> Option<usize> {
        self.active.highlighter.as_ref()?.align_column(
            self.active.buffer.rope(),
            anchor,
            ref_byte,
            target_row,
        )
    }

    /// Byte ranges to highlight for matching-delimiter display (Emacs
    /// `show-paren-mode`): the bracket at point (block-cursor style) or just
    /// before it, together with its match — each one grapheme wide. Empty when
    /// point isn't on a bracket, or the bracket has no match. Computed fresh per
    /// frame by the painter, so it always tracks the cursor.
    pub(crate) fn show_paren_ranges(&self) -> Vec<Range<usize>> {
        let p = self.point();
        let at = |b: usize, e: usize| self.active.buffer.slice_to_string(b..e);
        // Prefer the bracket the cursor sits on (the char "after" point); else
        // the closer the cursor just moved past.
        let delim = if p < self.active.buffer.len()
            && matches!(
                at(p, self.active.buffer.next_grapheme(p)).as_str(),
                "(" | "[" | "{"
            ) {
            Some(p)
        } else {
            let prev = self.active.buffer.prev_grapheme(p);
            (prev < p && matches!(at(prev, p).as_str(), ")" | "]" | "}")).then_some(prev)
        };
        let Some(d) = delim else {
            return Vec::new();
        };
        match self.bracket_match(d) {
            Some(m) => vec![
                d..self.active.buffer.next_grapheme(d),
                m..self.active.buffer.next_grapheme(m),
            ],
            None => Vec::new(),
        }
    }

    /// The matching delimiter for the bracket at `byte` — structurally via the
    /// parse tree when the buffer has one, else a balanced text scan (plain-text
    /// buffers, or a grammar where the tree lookup misses).
    pub(super) fn bracket_match(&self, byte: usize) -> Option<usize> {
        if let Some(m) = self
            .active
            .highlighter
            .as_ref()
            .and_then(|h| h.bracket_match(byte))
        {
            return Some(m);
        }
        // Lisp: a reader-aware match, so a paren in a string, a `;` comment or a
        // `#\(` char literal never pairs. Bounded like the plain scan.
        if self.is_lisp_buffer() && self.active.buffer.len() <= LISP_MATCH_LIMIT {
            return crate::sexp::matching_bracket(&self.active.buffer.full_text(), byte);
        }
        self.scan_bracket_match(byte)
    }

    /// Whether the active buffer's language gets Lisp (reader-aware) editing.
    pub(super) fn is_lisp_buffer(&self) -> bool {
        self.active_language()
            .as_deref()
            .is_some_and(is_lisp_language)
    }

    /// The opener matching the closing bracket at `closer`, by scanning the
    /// text backwards with nesting — skipping brackets inside single-line
    /// `"…"` / `'…'` strings and `//` comments, which a plain balanced scan
    /// would count. For an error-laden parse, where the tree's pairing can't be
    /// trusted. Bounded to a few thousand lines back.
    pub(super) fn opener_by_text(&self, closer: usize) -> Option<usize> {
        let close = self.active.buffer.slice_to_string(closer..closer + 1);
        let (open, close) = match close.as_str() {
            "}" => (b'{', b'}'),
            "]" => (b'[', b']'),
            ")" => (b'(', b')'),
            _ => return None,
        };
        let first = self.active.buffer.line_index_at_byte(closer);
        let mut depth = 0usize;
        for row in (first.saturating_sub(5000)..=first).rev() {
            let lr = self.active.buffer.line_range(row);
            let end = if row == first { closer } else { lr.end };
            let line = self.active.buffer.slice_to_string(lr.start..end);
            // This line's code-level brackets of our kind, left to right.
            let mut brackets = Vec::new();
            let mut quote: Option<u8> = None;
            let bytes = line.as_bytes();
            let mut k = 0;
            while k < bytes.len() {
                let c = bytes[k];
                match quote {
                    Some(q) => {
                        if c == b'\\' {
                            k += 1;
                        } else if c == q {
                            quote = None;
                        }
                    }
                    // A quote opens a string only if it closes on this line, so a
                    // Rust lifetime (`&'a str`) isn't taken for one.
                    None if (c == b'"' || c == b'\'') && bytes[k + 1..].contains(&c) => {
                        quote = Some(c);
                    }
                    None if c == b'/' && bytes.get(k + 1) == Some(&b'/') => break,
                    None if c == open || c == close => brackets.push((k, c)),
                    None => {}
                }
                k += 1;
            }
            for &(k, c) in brackets.iter().rev() {
                if c == close {
                    depth += 1;
                } else if depth == 0 {
                    return Some(lr.start + k);
                } else {
                    depth -= 1;
                }
            }
        }
        None
    }

    /// Balanced bracket scan over buffer text (counting only the delimiter's own
    /// kind), bounded so a keypress can't scan an enormous buffer. Not string- or
    /// comment-aware — that's what the tree-sitter path in [`Self::bracket_match`]
    /// is for; this is the no-grammar fallback.
    pub(super) fn scan_bracket_match(&self, byte: usize) -> Option<usize> {
        let rope = self.active.buffer.rope();
        if byte >= rope.len_bytes() {
            return None;
        }
        let total = rope.len_chars();
        let mut ci = rope.byte_to_char(byte);
        let (open, close, forward) = match rope.char(ci) {
            '(' => ('(', ')', true),
            '[' => ('[', ']', true),
            '{' => ('{', '}', true),
            ')' => ('(', ')', false),
            ']' => ('[', ']', false),
            '}' => ('{', '}', false),
            _ => return None,
        };
        const LIMIT: usize = 200_000;
        let mut depth = 0i32;
        for _ in 0..LIMIT {
            let c = rope.char(ci);
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
            }
            if depth == 0 {
                return Some(rope.char_to_byte(ci));
            }
            if forward {
                ci += 1;
                if ci >= total {
                    return None;
                }
            } else if ci == 0 {
                return None;
            } else {
                ci -= 1;
            }
        }
        None
    }

    /// Columns to add per structural indent level for the active buffer's
    /// language: a per-language convention (e.g. OCaml is 2, matching ocamlformat)
    /// when one exists, otherwise the global `tab-width`. This is the indent
    /// *step*, distinct from how wide a literal tab renders.
    pub(super) fn structural_indent_width(&self, cx: &mut Context<Self>) -> usize {
        let lang = self.active_language();
        cx.global::<crate::settings::Settings>()
            .tab_width_for(lang.as_deref())
    }

    /// Whether `line` leaves a block open for the line after it, judged from
    /// the line alone. True when an `indent-after` line rule matches (`^word`:
    /// the line starts with it; `~word`: it contains it), or — when `flat`:
    /// the parse is broken and the tree saw no depth change across the line —
    /// when the line parsed in isolation leaves a scope open
    /// ([`Highlighter::line_shape`]) or ends in an opening bracket or a plain
    /// `indent-after` token. A line that ends with a terminator (`… end`)
    /// opens nothing.
    ///
    /// [`Highlighter::line_shape`]: highlights::highlight::Highlighter::line_shape
    pub(super) fn line_opens_block(&self, line: &str, flat: bool, indent_after: &str) -> bool {
        let Some(h) = self.active.highlighter.as_ref() else {
            return false;
        };
        let (Some(first), Some(last)) = (
            line.split_whitespace().next(),
            line.split_whitespace().next_back(),
        ) else {
            return false;
        };
        let word = |t: &str| -> String {
            t.chars()
                .skip_while(|c| !c.is_alphanumeric())
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect()
        };
        let closed = line.split_whitespace().count() > 1 && h.is_outdent_token(&word(last));
        if !closed
            && indent_after.split_whitespace().any(|rule| {
                if let Some(w) = rule.strip_prefix('^') {
                    word(first) == w
                } else if let Some(w) = rule.strip_prefix('~') {
                    line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .any(|t| t == w)
                } else {
                    false
                }
            })
        {
            return true;
        }
        if !flat {
            return false;
        }
        // A lone opening tag (`<div class="a">`, or `<Foo` with its attributes
        // still to come) — markup the parser can't nest until it is closed.
        let text = line.trim();
        let tag = text.starts_with('<')
            && text[1..].starts_with(|c: char| c.is_alphabetic())
            && !text.contains("</")
            && !text.ends_with("/>");
        tag || text.ends_with(['{', '[', '('])
            || h.line_shape(line).is_some_and(|(opens, _)| opens)
            || (!closed && indent_after.split_whitespace().any(|rule| rule == last))
    }

    /// Whether `byte` sits in a stretch the parser gave up on (see
    /// [`highlights::highlight::Highlighter::in_error`]).
    pub(super) fn parse_gave_up(&self, byte: usize) -> bool {
        self.active
            .highlighter
            .as_ref()
            .is_some_and(|h| h.in_error(byte))
    }

    /// Whether the active buffer's parse contains an error anywhere.
    pub(super) fn parse_broken(&self) -> bool {
        self.active
            .highlighter
            .as_ref()
            .and_then(|h| h.tree())
            .is_some_and(|t| t.root_node().has_error())
    }

    /// The tree's structural depth for existing line `row`, anchored on its
    /// first non-blank (the reindent view). `None` for a blank line or
    /// without an indent query.
    pub(super) fn line_tree_level(&self, row: usize) -> Option<usize> {
        let line = self.active.buffer.line_range(row);
        let text = self.active.buffer.slice_to_string(line.clone());
        let lead = text.len() - text.trim_start().len();
        if lead == text.len() {
            return None;
        }
        let at = line.start + lead;
        self.tree_indent(at, at, row, Some(at))
    }

    /// The last whitespace-delimited token on the line containing `byte`, up to
    /// `byte` (so a mid-line split sees the token before the cursor). `None` if
    /// the line is blank before the point. Powers the trailing-token indent rules
    /// (`indent-after` / `align-after`) — e.g. detecting a line that ends in `->`.
    pub(super) fn trailing_token(&self, byte: usize) -> Option<String> {
        let line = self.active.buffer.line_range_at(byte);
        let text = self.active.buffer.slice_to_string(line.start..byte);
        text.split_whitespace().next_back().map(str::to_string)
    }

    /// The display width (in columns) of the leading whitespace on the line
    /// containing `byte`, counting a tab as one `tab` step. Used as an indent
    /// floor so a plain RET never dedents below the current line.
    pub(super) fn line_leading_width(&self, byte: usize, tab: usize) -> usize {
        let line = self.active.buffer.line_range_at(byte);
        self.active
            .buffer
            .slice_to_string(line)
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { tab } else { 1 })
            .sum()
    }

    /// Byte where the nearest non-whitespace grapheme before `from` begins, or 0
    /// if only whitespace precedes it. Anchors a fresh line's indentation to the
    /// previous line's syntax (e.g. a compound-statement header) rather than the
    /// blank position just past the newline.
    pub(super) fn prev_nonspace(&self, from: usize) -> usize {
        let mut a = from;
        while a > 0 {
            let prev = self.active.buffer.prev_grapheme(a);
            if self
                .active
                .buffer
                .slice_to_string(prev..a)
                .chars()
                .all(char::is_whitespace)
            {
                a = prev;
            } else {
                return prev;
            }
        }
        0
    }

    /// Replace the current line's leading whitespace with `target` columns of
    /// indentation (tabs+spaces when `indent-tabs-mode` is on, else spaces),
    /// keeping point in the same place relative to the line's text (Emacs TAB
    /// reindent). A no-op move when the line already has the desired indent.
    pub(super) fn reindent_current_line(&mut self, target: usize, cx: &mut Context<Self>) {
        let p = self.point();
        let line = self.active.buffer.line_range_at(p);
        let line_text = self.active.buffer.slice_to_string(line.clone());
        let cur: String = line_text
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let cur_bytes = cur.len();
        let indent_end = line.start + cur_bytes;
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        let use_tabs = self.use_tabs(cx);
        let desired = indent_string(target, tab, use_tabs);
        if cur == desired {
            if p < indent_end {
                self.move_to(indent_end, cx);
            }
            return;
        }
        let desired_len = desired.len();
        self.edit(line.start..indent_end, &desired);
        let new_indent_end = line.start + desired_len;
        let cursor = if p <= indent_end {
            new_indent_end
        } else {
            (p + desired_len).saturating_sub(cur_bytes)
        };
        self.collapse_to(cursor);
        cx.notify();
    }

    /// electric-indent for a just-typed closing bracket: when it is the first
    /// thing on its line, reindent the line so the closer lines up with its
    /// opener's line (`{` … `}`), rather than staying at the body's depth until
    /// a TAB. Matching via the opener — not the indent query — keeps this right
    /// while an outer bracket is still unclosed and the tree can't place the
    /// line. Only for languages with a structural indent query.
    pub(super) fn electric_closer_reindent(&mut self, cx: &mut Context<Self>) {
        if !cx.global::<crate::settings::Settings>().electric_indent()
            || self.has_extra_cursors()
            || self
                .active_language()
                .as_deref()
                .is_some_and(is_lisp_language)
            || !(self
                .active
                .highlighter
                .as_ref()
                .is_some_and(|h| h.has_indent_query())
                || self.bracket_indent_fallback())
        {
            return;
        }
        let p = self.point();
        let closer = self.active.buffer.prev_grapheme(p);
        let line = self.active.buffer.line_range_at(closer);
        if !self
            .active
            .buffer
            .slice_to_string(line.start..closer)
            .chars()
            .all(|c| c == ' ' || c == '\t')
        {
            return;
        }
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        // Mid-edit the parse usually has an error, and then the tree's pairing
        // is a guess: `{ "a": {…}, {` ⏎ `}` reads that `}` as closing the
        // OUTER object. Trust the tree only when it parsed cleanly.
        let clean = self
            .active
            .highlighter
            .as_ref()
            .and_then(|h| h.tree())
            .is_some_and(|t| !t.root_node().has_error());
        let open = if clean {
            self.bracket_match(closer)
        } else {
            self.opener_by_text(closer)
        };
        match open {
            Some(open) if open < line.start => {
                let target = self.line_leading_width(open, tab);
                self.reindent_current_line(target, cx);
            }
            _ => {
                let step = self.structural_indent_width(cx);
                self.structural_reindent_line(step, cx);
            }
        }
    }

    pub(super) fn open_line(&mut self, cx: &mut Context<Self>) {
        let start = self.active.selected_range.start;
        self.edit(self.active.selected_range.clone(), "\n");
        self.move_to(start, cx);
    }

    pub(super) fn indent_for_tab(&mut self, cx: &mut Context<Self>) {
        let electric = cx.global::<crate::settings::Settings>().electric_indent();
        let step = self.structural_indent_width(cx);
        // With a region active, TAB shifts the lines it spans one step right
        // (Emacs `indent-for-tab-command` hands off to `indent-region`). The
        // self-insert fallback below REPLACES the selection, so without this a
        // stray TAB over a mouse-drag selection silently swallows it.
        if let Some(region) = self.region() {
            self.indent_region(region, step, cx);
            return;
        }
        if electric && !self.has_extra_cursors() && self.structural_reindent_line(step, cx) {
            return;
        }
        // No indent query, but still code: TAB on a line opening with a
        // closing bracket lines it up with its opener's line, as typing the
        // closer does.
        if electric && !self.has_extra_cursors() && self.bracket_indent_fallback() {
            let line = self.active.buffer.line_range_at(self.point());
            let text = self.active.buffer.slice_to_string(line.clone());
            let lead = text.len() - text.trim_start().len();
            if text[lead..].starts_with(['}', ']', ')'])
                && let Some(open) = self.opener_by_text(line.start + lead)
                && open < line.start
            {
                let tab = cx.global::<crate::settings::Settings>().tab_width();
                let target = self.line_leading_width(open, tab);
                self.reindent_current_line(target, cx);
                return;
            }
        }
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        let use_tabs = self.use_tabs(cx);
        let pad = if use_tabs {
            "\t".to_string()
        } else {
            indent_string(step, tab, false)
        };
        self.insert_text(&pad, cx);
    }

    /// Reindent point's line from the language's structure: the Lisp aligner,
    /// or the tree-sitter indent / align queries. False when neither knows
    /// (no grammar or indent query) — the line is left alone.
    pub(super) fn structural_reindent_line(&mut self, step: usize, cx: &mut Context<Self>) -> bool {
        {
            // Lisp: paren-aligning reindent.
            if self
                .active_language()
                .as_deref()
                .is_some_and(is_lisp_language)
            {
                self.lisp_reindent_line(cx);
                return true;
            }
            // Tree-sitter structural reindent of the current line.
            let line = self.active.buffer.line_range_at(self.point());
            let line_text = self.active.buffer.slice_to_string(line.clone());
            let lead_bytes: usize = line_text
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(char::len_utf8)
                .sum();
            let ref_byte = if lead_bytes < line_text.len() {
                line.start + lead_bytes
            } else {
                line.start
            };
            let target_row = self.active.buffer.byte_to_position(line.start).0;
            // A line opening with a closing bracket while the parse is broken
            // (an outer bracket still unclosed, mid-edit): the tree can't place
            // it and would say column 0. Line it up with its opener's line by
            // text instead — what typing the closer itself does.
            let has_query = self
                .active
                .highlighter
                .as_ref()
                .is_some_and(|h| h.has_indent_query());
            let broken = self
                .active
                .highlighter
                .as_ref()
                .and_then(|h| h.tree())
                .is_some_and(|t| t.root_node().has_error());
            if has_query
                && broken
                && matches!(
                    line_text[lead_bytes..].chars().next(),
                    Some('}' | ']' | ')')
                )
                && let Some(open) = self.opener_by_text(ref_byte)
                && open < line.start
            {
                let tab = cx.global::<crate::settings::Settings>().tab_width();
                let target = self.line_leading_width(open, tab);
                self.reindent_current_line(target, cx);
                return true;
            }
            // Reindent anchors on the line's own content (no scan back), so a
            // line that belongs outside an enclosing block isn't pulled into it.
            // Column alignment (`@align`/`@anchor`) wins over the step model, the
            // same precedence the newline path uses.
            if let Some(col) = self.tree_align(ref_byte, ref_byte, target_row) {
                self.reindent_current_line(col, cx);
                return true;
            }
            // With the parse broken somewhere, depths are only meaningful
            // relative to each other (see `newline`): place the line off the
            // one above by the tree's depth change between them. Where the
            // tree sees none — a stretch it gave up on reads flat — the lines
            // themselves decide: a step in if the one above opens a block, a
            // step out if this one starts with a dedenting token (`end`,
            // `else`).
            if broken
                && let Some(own) = self.tree_indent(ref_byte, ref_byte, target_row, Some(ref_byte))
                && let Some(prev_row) = (0..target_row).rev().find(|r| {
                    !self
                        .active
                        .buffer
                        .slice_to_string(self.active.buffer.line_range(*r))
                        .trim()
                        .is_empty()
                })
                && let Some(prev_level) = self.line_tree_level(prev_row)
            {
                let tab = cx.global::<crate::settings::Settings>().tab_width();
                let prev = self.active.buffer.line_range(prev_row);
                let prev_text = self.active.buffer.slice_to_string(prev.clone());
                let mut target = (self.line_leading_width(prev.start, tab) + own * step)
                    .saturating_sub(prev_level * step);
                if own == prev_level && self.parse_gave_up(ref_byte) {
                    let lang = self.active_language();
                    let indent_after = cx
                        .global::<crate::settings::Settings>()
                        .indent_after(lang.as_deref());
                    if self.line_opens_block(&prev_text, true, &indent_after) {
                        target += step;
                    }
                    let closes = self
                        .active
                        .highlighter
                        .as_ref()
                        .and_then(|h| h.line_shape(&line_text))
                        .is_some_and(|(_, closes)| closes);
                    if closes {
                        target = target.saturating_sub(step);
                    }
                }
                self.reindent_current_line(target, cx);
                return true;
            }
            if let Some(level) = self.tree_indent(ref_byte, ref_byte, target_row, Some(ref_byte)) {
                self.reindent_current_line(level * step, cx);
                return true;
            }
        }
        false
    }

    /// Vim `=` over (0-based) lines `first..=last`: each non-blank line is
    /// reindented structurally, or — with no grammar to ask — to the previous
    /// non-blank line's indentation (`autoindent`). The cursor lands on the
    /// first line's first non-blank.
    pub(super) fn reindent_lines(&mut self, first: usize, last: usize, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            return;
        }
        let step = self.structural_indent_width(cx).max(1);
        let last = last.min(self.active.buffer.line_count().saturating_sub(1));
        self.begin_undo_group();
        for line in first..=last {
            let lr = self.active.buffer.line_range(line);
            let text = self.active.buffer.slice_to_string(lr.clone());
            if text.trim().is_empty() {
                continue;
            }
            self.collapse_to(lr.start);
            if self.structural_reindent_line(step, cx) {
                continue;
            }
            let prev = (0..line).rev().find_map(|l| {
                let t = self
                    .active
                    .buffer
                    .slice_to_string(self.active.buffer.line_range(l));
                (!t.trim().is_empty()).then(|| {
                    t.chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .map(|c| if c == '\t' { step } else { 1 })
                        .sum::<usize>()
                })
            });
            if let Some(col) = prev {
                self.reindent_current_line(col, cx);
            }
        }
        self.end_undo_group();
        let start = self.active.buffer.line_range(first).start;
        self.collapse_to(self.first_non_blank(start));
        cx.notify();
    }

    /// Shift every line `region` touches `step` columns right, as one undo unit,
    /// leaving the (now wider) lines selected so repeated TABs keep indenting.
    /// Blank lines are skipped, matching Emacs's `indent-region`.
    pub(super) fn indent_region(
        &mut self,
        region: Range<usize>,
        step: usize,
        cx: &mut Context<Self>,
    ) {
        let first = self.active.buffer.line_index_at_byte(region.start);
        // `region.end` is exclusive: a selection that stops at a line's start
        // must not indent that line, so anchor on the last byte inside it.
        let last_byte = region.end.saturating_sub(1).max(region.start);
        let last = self.active.buffer.line_index_at_byte(last_byte);
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        let use_tabs = self.use_tabs(cx);
        self.begin_undo_group();
        self.shift_line_range(first, last, 1, step, tab, use_tabs);
        self.end_undo_group();
        self.active.selected_range =
            self.active.buffer.line_range(first).start..self.active.buffer.line_range(last).end;
        self.active.selection_reversed = false;
        self.active.marked_range = None;
        self.active.mark_active = true;
        self.ensure_cursor_visible();
        cx.notify();
    }

    /// Shift (0-based) lines `first..=last` one `step` right (`dir` >= 0) or
    /// left, skipping blank lines; outdenting removes up to `step` columns of
    /// leading whitespace (a tab counts as the whole step). No undo grouping —
    /// callers group.
    pub(super) fn shift_line_range(
        &mut self,
        first: usize,
        last: usize,
        dir: isize,
        step: usize,
        tab: usize,
        use_tabs: bool,
    ) {
        let pad = if use_tabs {
            "\t".to_string()
        } else {
            indent_string(step, tab, false)
        };
        // Bottom-up, so an earlier line's edit can't shift the offsets of the
        // lines still to come.
        for line in (first..=last).rev() {
            let lr = self.active.buffer.line_range(line);
            if lr.end <= lr.start {
                continue; // blank line: vim leaves it alone
            }
            if dir >= 0 {
                self.edit(lr.start..lr.start, &pad);
            } else {
                let text = self.active.buffer.slice_to_string(lr.clone());
                let mut cols = 0;
                let mut bytes = 0;
                for c in text.chars() {
                    if cols >= step {
                        break;
                    }
                    match c {
                        ' ' => cols += 1,
                        '\t' => cols = step,
                        _ => break,
                    }
                    bytes += c.len_utf8();
                }
                if bytes > 0 {
                    self.edit(lr.start..lr.start + bytes, "");
                }
            }
        }
    }

    /// Shift the lines spanned by the region (or, with no region, the current
    /// line) one indent step right (`dir` +1) or left (`dir` -1) — vim `>>` /
    /// `<<` and visual `>` / `<`, Helix `>` / `<`. Outdenting removes up to
    /// `step` columns of leading whitespace, counting a tab as a full step, and
    /// never touches a line that has none. The cursor lands on the first
    /// non-blank of the first shifted line, the way vim leaves it.
    ///
    /// Unlike [`Self::indent_region`] (Emacs `indent-for-tab-command`'s
    /// helper, which re-establishes the region) this drops the selection when
    /// there wasn't one, so `>>` in Normal state doesn't leave a highlight.
    /// First and last 0-based lines inside the accessible (narrowed) region.
    fn accessible_line_bounds(&self) -> (usize, usize) {
        let accessible = self.accessible();
        let min_line = self.active.buffer.line_index_at_byte(accessible.start);
        let max_line = if accessible.end == self.active.buffer.len() {
            self.active.buffer.line_count().saturating_sub(1)
        } else if accessible.end > accessible.start
            && self.active.buffer.line_range_at(accessible.end).start == accessible.end
        {
            let last_acc = self.active.buffer.prev_grapheme(accessible.end);
            self.active.buffer.line_index_at_byte(last_acc)
        } else {
            self.active.buffer.line_index_at_byte(accessible.end)
        };
        (min_line, max_line.max(min_line))
    }

    pub(super) fn shift_lines(&mut self, dir: isize, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            return;
        }
        let step = self.structural_indent_width(cx).max(1);
        let (min_line, max_line) = self.accessible_line_bounds();
        let tab = cx.global::<crate::settings::Settings>().tab_width();
        let use_tabs = self.use_tabs(cx);

        // Multi-cursor (Helix `C >` / `C <` and multiple-cursors mode): shift
        // every line touched by any selection once (bottom-up, one undo group)
        // and re-place each selection on its shifted line(s).
        if !self.extra_cursors.is_empty() {
            let spans: Vec<(usize, usize, bool)> = self
                .all_selections()
                .into_iter()
                .map(|(a, h)| {
                    if a == h {
                        let line = self
                            .active
                            .buffer
                            .line_index_at_byte(a)
                            .clamp(min_line, max_line);
                        (line, line, false)
                    } else {
                        let lo = a.min(h);
                        let hi = a.max(h);
                        let first = self
                            .active
                            .buffer
                            .line_index_at_byte(lo)
                            .clamp(min_line, max_line);
                        let last_byte = self.active.buffer.prev_grapheme(hi).max(lo);
                        let last = self
                            .active
                            .buffer
                            .line_index_at_byte(last_byte)
                            .clamp(first, max_line);
                        (first, last, true)
                    }
                })
                .collect();
            let mut lines: Vec<usize> = spans
                .iter()
                .flat_map(|&(first, last, _)| first..=last)
                .collect();
            lines.sort_unstable();
            lines.dedup();
            self.begin_undo_group();
            for line in lines.into_iter().rev() {
                self.shift_line_range(line, line, dir, step, tab, use_tabs);
            }
            self.end_undo_group();
            let new_sels: Vec<(usize, usize)> = spans
                .into_iter()
                .map(|(first, last, had_region)| {
                    if had_region {
                        (
                            self.active.buffer.line_range(first).start,
                            self.active.buffer.line_range(last).end,
                        )
                    } else {
                        let pos = self.first_non_blank(self.active.buffer.line_range(first).start);
                        (pos, pos)
                    }
                })
                .collect();
            self.set_selections(new_sels, cx);
            return;
        }

        let had_region = self.region().is_some();
        let region = self
            .region()
            .unwrap_or_else(|| self.active.buffer.line_range_at(self.point()));
        let first = self
            .active
            .buffer
            .line_index_at_byte(region.start)
            .clamp(min_line, max_line);
        // `region.end` is exclusive: a selection stopping at a line's start must
        // not shift that line.
        let last_byte = if region.end > region.start {
            self.active
                .buffer
                .prev_grapheme(region.end)
                .max(region.start)
        } else {
            region.start
        };
        let mut last = self
            .active
            .buffer
            .line_index_at_byte(last_byte)
            .clamp(first, max_line);
        // `3>>`: a count (count-aware dispatch) shifts that many lines, clamped
        // to the accessible (narrowed) region.
        if !had_region && self.prefix_count > 1 {
            last = (first + self.prefix_count - 1).min(max_line);
        }
        self.begin_undo_group();
        self.shift_line_range(first, last, dir, step, tab, use_tabs);
        self.end_undo_group();
        if had_region {
            self.active.selected_range =
                self.active.buffer.line_range(first).start..self.active.buffer.line_range(last).end;
            self.active.selection_reversed = false;
            self.active.marked_range = None;
            self.active.mark_active = true;
        } else {
            let start = self.active.buffer.line_range(first).start;
            self.collapse_to(self.first_non_blank(start));
        }
        self.ensure_cursor_visible();
        cx.notify();
    }

    /// `reindent-region` (Emacs `indent-region`, `C-M-\`): reindent every line
    /// of the region — the whole buffer with no region — from the language's
    /// structure, as one undo unit. Unlike `indent-region` (the vim `>` shift),
    /// this sets each line to its computed depth. Refused for buffers with no
    /// structural indenter, where it could only flatten the text.
    pub(super) fn reindent_region(&mut self, cx: &mut Context<Self>) {
        if self.refuse_read_only(cx) {
            return;
        }
        let structural = self
            .active_language()
            .as_deref()
            .is_some_and(is_lisp_language)
            || self
                .active
                .highlighter
                .as_ref()
                .is_some_and(|h| h.has_indent_query());
        if !structural {
            self.status = "No indentation rules for this buffer".into();
            cx.notify();
            return;
        }
        let (min_line, max_line) = self.accessible_line_bounds();
        let (first, last) = match self.region() {
            Some(r) => {
                let first = self
                    .active
                    .buffer
                    .line_index_at_byte(r.start)
                    .clamp(min_line, max_line);
                let last_byte = if r.end > r.start {
                    self.active.buffer.prev_grapheme(r.end).max(r.start)
                } else {
                    r.start
                };
                let last = self
                    .active
                    .buffer
                    .line_index_at_byte(last_byte)
                    .clamp(first, max_line);
                (first, last)
            }
            None => (min_line, max_line),
        };
        // Keep point on its line, the same distance past the first non-blank.
        let p = self.point();
        let row = self.active.buffer.line_index_at_byte(p);
        let fnb = self.first_non_blank(self.active.buffer.line_range(row).start);
        let past = p.saturating_sub(fnb);
        self.reindent_lines(first, last, cx);
        let lr = self.active.buffer.line_range(row);
        let fnb = self.first_non_blank(lr.start);
        self.collapse_to((fnb + past).min(lr.end));
        self.ensure_cursor_visible();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::indent_string;

    #[test]
    fn indent_string_respects_tabs_and_spaces() {
        assert_eq!(indent_string(8, 4, false), "        ");
        assert_eq!(indent_string(8, 4, true), "\t\t");
        assert_eq!(indent_string(6, 4, true), "\t  ");
        assert_eq!(indent_string(3, 4, true), "   ");
        assert_eq!(indent_string(0, 4, true), "");
        assert_eq!(indent_string(4, 0, true), "    ");
    }
}
