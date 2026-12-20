//! Scheme source indexing: definitions, local scopes, docstrings, and symbol spans.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::DEFINERS;
use crate::sexp::{self, Kind, Node};

/// One definition found by the reader.
pub(super) struct Definition {
    pub(super) name: String,
    /// Byte range of the defined name.
    pub(super) start: usize,
    pub(super) end: usize,
    /// Whether it is at top level (vs an internal define).
    pub(super) top_level: bool,
    /// Byte range of the form *containing* the definition (for scoping an
    /// internal define's rename), or the whole text at top level.
    pub(super) scope: (usize, usize),
    /// `(define (f …) …)` / lambda-valued: a function rather than a value.
    pub(super) function: bool,
    /// The defining form's head (`define`, `struct`, …).
    pub(super) head: String,
}

/// An atom's text without its quote prefix (`'name` → `name`), and where that
/// text starts.
fn atom_body<'t>(text: &'t str, node: &Node) -> (usize, &'t str) {
    let raw = &text[node.start..node.end];
    let body = raw.trim_start_matches(['\'', '`', ',', '@']);
    let body = body.strip_prefix("#'").unwrap_or(body);
    (node.end - body.len(), body)
}

/// Every definition in `text`, in document order (top-level and internal).
pub(super) fn definitions(text: &str) -> Vec<Definition> {
    let parsed = sexp::parse(text);
    definitions_in(text, &parsed)
}

pub(super) fn definitions_in(text: &str, parsed: &sexp::Parsed) -> Vec<Definition> {
    let mut out = Vec::new();
    // (siblings, depth, enclosing form's range)
    let mut stack: Vec<(&[Node], usize, (usize, usize))> =
        vec![(&parsed.nodes, 0, (0, text.len()))];
    while let Some((nodes, depth, scope)) = stack.pop() {
        for node in nodes.iter().rev() {
            if !node.children.is_empty() {
                stack.push((&node.children, depth + 1, (node.start, node.end)));
            }
        }
        for node in nodes {
            // An unquoted `( … )` form whose head is a symbol.
            let Kind::List { open, .. } = node.kind else {
                continue;
            };
            if node.start != open || text.as_bytes()[open] != b'(' {
                continue;
            }
            let [head, target, rest @ ..] = node.children.as_slice() else {
                continue;
            };
            if !matches!(head.kind, Kind::Atom) {
                continue;
            }
            let head_name = &text[head.start..head.end];
            if !DEFINERS.contains(&head_name) {
                continue;
            }
            let (name_node, function) = match target.kind {
                Kind::Atom => (
                    target,
                    rest.first().is_some_and(|v| {
                        v.children
                            .first()
                            .is_some_and(|h| matches!(&text[h.start..h.end], "lambda" | "λ"))
                    }),
                ),
                Kind::List { .. } => match target.children.first() {
                    Some(n) if matches!(n.kind, Kind::Atom) => (n, true),
                    _ => continue,
                },
                Kind::Str { .. } => continue,
            };
            let (start, name) = atom_body(text, name_node);
            out.push(Definition {
                name: name.to_string(),
                start,
                end: name_node.end,
                top_level: depth == 0,
                scope: if depth == 0 { (0, text.len()) } else { scope },
                function,
                head: head_name.to_string(),
            });
        }
    }
    out.sort_by_key(|d| d.start);
    out
}

/// Byte ranges of every reference to `sym` in `text`: atoms whose name (after
/// any quote prefix) is exactly `sym`. Strings, comments and `#:keyword`s never
/// match.
fn symbol_occurrences_in(text: &str, parsed: &sexp::Parsed, sym: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut stack: Vec<&Node> = parsed.nodes.iter().collect();
    while let Some(node) = stack.pop() {
        match node.kind {
            Kind::Atom => {
                let (start, body) = atom_body(text, node);
                if body == sym {
                    out.push((start, node.end));
                }
            }
            Kind::List { .. } => stack.extend(node.children.iter()),
            Kind::Str { .. } => {}
        }
    }
    out.sort_unstable();
    out
}

/// The references a rename / find-references of `sym` should touch: inside an
/// internal define's enclosing form only; for a top-level one, everywhere
/// except where a local binding of the same name shadows it.
pub(super) fn scoped_occurrences_in(
    text: &str,
    parsed: &sexp::Parsed,
    defs: &[Definition],
    sym: &str,
) -> Vec<(usize, usize)> {
    let def = defs
        .iter()
        .find(|d| d.name == sym && d.top_level)
        .or_else(|| defs.iter().find(|d| d.name == sym));
    let occurrences = symbol_occurrences_in(text, parsed, sym);
    match def {
        Some(d) if !d.top_level => occurrences
            .into_iter()
            .filter(|(s, _)| *s >= d.scope.0 && *s < d.scope.1)
            .collect(),
        Some(d) => {
            let binders = local_binder_sites_in(text, parsed, sym);
            let analyzed = crate::analyze::Parsed::new(text);
            occurrences
                .into_iter()
                .filter(|(s, _)| {
                    *s == d.start
                        || (!binders.contains(s)
                            && !analyzed
                                .as_ref()
                                .is_some_and(|p| p.local_bindings_at(*s).contains(sym)))
                })
                .collect()
        }
        None => occurrences,
    }
}

/// Byte starts of every spot that *binds* `sym` locally: a lambda or define
/// parameter, a let-family binding (or a named let's name), or an internal
/// define of that name. A reference to a top-level `sym` is never one of these.
fn local_binder_sites_in(text: &str, parsed: &sexp::Parsed, sym: &str) -> HashSet<usize> {
    let mut out = HashSet::new();
    let atom_named = |n: &Node| matches!(n.kind, Kind::Atom) && atom_body(text, n).1 == sym;
    let add_atoms = |nodes: &[Node], out: &mut HashSet<usize>| {
        for n in nodes.iter().filter(|n| atom_named(n)) {
            out.insert(atom_body(text, n).0);
        }
    };
    // (nodes, depth)
    let mut stack: Vec<(&[Node], usize)> = vec![(&parsed.nodes, 0)];
    while let Some((nodes, depth)) = stack.pop() {
        for node in nodes {
            if !node.children.is_empty() {
                stack.push((&node.children, depth + 1));
            }
            let [head, second, rest @ ..] = node.children.as_slice() else {
                continue;
            };
            if !matches!(head.kind, Kind::Atom) {
                continue;
            }
            match &text[head.start..head.end] {
                "define" | "define/contract" | "define-command" => match second.kind {
                    // Params; an internal define's own name binds locally too.
                    Kind::List { .. } => {
                        let names = &second.children;
                        if depth > 0 {
                            add_atoms(&names[..names.len().min(1)], &mut out);
                        }
                        add_atoms(names.get(1..).unwrap_or_default(), &mut out);
                    }
                    Kind::Atom if depth > 0 => add_atoms(std::slice::from_ref(second), &mut out),
                    _ => {}
                },
                "lambda" | "λ" => match second.kind {
                    Kind::List { .. } => add_atoms(&second.children, &mut out),
                    _ => add_atoms(std::slice::from_ref(second), &mut out),
                },
                "let" | "let*" | "letrec" | "letrec*" | "let-values" => {
                    let bindings = match second.kind {
                        // Named let: the name, then the bindings.
                        Kind::Atom => {
                            add_atoms(std::slice::from_ref(second), &mut out);
                            rest.first()
                        }
                        _ => Some(second),
                    };
                    for binding in bindings.map(|b| b.children.as_slice()).unwrap_or_default() {
                        add_atoms(&binding.children[..binding.children.len().min(1)], &mut out);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Whether `name` is a valid identifier to rename to.
pub(super) fn valid_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(is_ident_char)
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// String arguments of `(include "…")`, `(require "…")` and `(load "…")` forms,
/// resolved against `dir`.
pub(super) fn referenced_files(text: &str, dir: &Path) -> Vec<PathBuf> {
    let parsed = sexp::parse(text);
    let mut out = Vec::new();
    for node in &parsed.nodes {
        let [head, rest @ ..] = node.children.as_slice() else {
            continue;
        };
        if !matches!(&text[head.start..head.end], "include" | "require" | "load") {
            continue;
        }
        for arg in rest {
            if let Kind::Str { closed: true } = arg.kind {
                let raw = &text[arg.start + 1..arg.end - 1];
                out.push(dir.join(raw));
            }
        }
    }
    out
}

/// Names defined by the files `text` includes / requires / loads (relative to
/// `dir`), so calls into them aren't "unknown" and they complete. One level
/// deep; unreadable or huge files are skipped.
pub(super) fn names_in_referenced_files(text: &str, dir: &Path) -> HashSet<String> {
    const MAX_BYTES: u64 = 1024 * 1024;
    referenced_files(text, dir)
        .into_iter()
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES))
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .flat_map(|src| definitions(&src).into_iter().map(|d| d.name))
        .collect()
}

/// Which argument of the innermost open call the end of `before` is in (0 =
/// the first argument), for `activeParameter`.
pub(super) fn active_argument_in(before: &str, parsed: &sexp::Parsed) -> usize {
    let Some(list) = sexp::innermost_open_list(parsed) else {
        return 0;
    };
    // Children after the head; a datum still being typed is the current one.
    let args = list.children.len().saturating_sub(1);
    let typing = list
        .children
        .last()
        .is_some_and(|c| c.end == before.len() && list.children.len() > 1);
    if typing { args - 1 } else { args }
}

/// An LSP `Location` for the byte range `start..end` of `buf`.
pub(super) fn range_location_in(
    buf: &crate::buffer::Buffer,
    uri: &str,
    start: usize,
    end: usize,
) -> Value {
    let (sl, sc) = buf.byte_to_position(start);
    let (el, ec) = buf.byte_to_position(end);
    json!({
        "uri": uri,
        "range": {
            "start": { "line": sl, "character": sc },
            "end": { "line": el, "character": ec }
        }
    })
}

/// An LSP `Location` for the byte range `start..end` of `text`.
pub(super) fn range_location(text: &str, uri: &str, start: usize, end: usize) -> Value {
    let buf = crate::buffer::Buffer::new(text);
    range_location_in(&buf, uri, start, end)
}

/// Whether `text` defines `sym` (at any depth). Gates rename to a document's
/// own symbols.
pub(super) fn defined_in_doc(text: &str, sym: &str) -> bool {
    definitions(text).iter().any(|d| d.name == sym)
}

/// The identifier covering `(line, character)` (UTF-16 column), or `None`.
/// Extends over identifier chars in both directions; a leading `'` is a boundary,
/// so a `'name` reference yields `name`.
pub(super) fn symbol_at(text: &str, line: usize, character: usize) -> Option<String> {
    symbol_at_span(text, line, character).map(|(name, _, _)| name)
}

/// Like [`symbol_at`] but also returns the token's `(start, end)` UTF-16 columns
/// on its line — used to report a rename range. Position/column conversion goes
/// through the canonical rope implementation in [`crate::buffer::Buffer`]; only
/// the identifier-boundary walk is local.
pub(super) fn symbol_at_span(
    text: &str,
    line: usize,
    character: usize,
) -> Option<(String, usize, usize)> {
    let line_str = text.lines().nth(line)?;
    let buf = crate::buffer::Buffer::new(line_str);
    let idx = buf.position_to_byte(0, character);
    let mut start = idx.min(line_str.len());
    while let Some(c) = line_str[..start].chars().next_back() {
        if !is_ident_char(c) {
            break;
        }
        start -= c.len_utf8();
    }
    let mut end = idx.min(line_str.len());
    while let Some(c) = line_str[end..].chars().next() {
        if !is_ident_char(c) {
            break;
        }
        end += c.len_utf8();
    }
    if start >= end {
        return None;
    }
    Some((
        line_str[start..end].to_string(),
        buf.byte_to_position(start).1,
        buf.byte_to_position(end).1,
    ))
}

/// A one-line LSP `Location` JSON at `(line, character)` spanning `sym`.
pub(super) fn location_json(uri: &str, line: usize, character: usize, sym: &str) -> Value {
    let len: usize = sym.chars().map(char::len_utf16).sum();
    json!({
        "uri": uri,
        "range": {
            "start": { "line": line, "character": character },
            "end": { "line": line, "character": character + len }
        }
    })
}

/// Map an LSP position `(line, utf16-col)` to a byte offset in `text`, via the
/// canonical rope conversion in [`crate::buffer::Buffer`]. For repeated
/// conversions over one document build the `Buffer` once instead.
pub(super) fn lsp_to_byte(text: &str, line: usize, character: usize) -> usize {
    crate::buffer::Buffer::new(text).position_to_byte(line, character)
}

/// A warning-severity (2) LSP diagnostic — used for heuristic findings.
pub(super) fn warning(start: (usize, usize), end: (usize, usize), message: &str) -> Value {
    diagnostic_with_severity(start, end, 2, message)
}

/// Scheme symbol-constituent characters (a superset of identifiers; good enough
/// for completion-prefix and symbol scraping).
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || "-_?!*+/<>=.:$%&~^".contains(c)
}

/// An LSP diagnostic object at the given LSP positions and severity.
fn diagnostic_with_severity(
    start: (usize, usize),
    end: (usize, usize),
    severity: u8,
    message: &str,
) -> Value {
    json!({
        "range": {
            "start": { "line": start.0, "character": start.1 },
            "end":   { "line": end.0,   "character": end.1 },
        },
        "severity": severity,
        "message": message,
    })
}

/// An error-severity (1) LSP diagnostic object at the given LSP positions.
pub(super) fn diagnostic(start: (usize, usize), end: (usize, usize), message: &str) -> Value {
    diagnostic_with_severity(start, end, 1, message)
}

/// Balance-check Steel source via [`sexp::parse`]'s structured errors:
/// unmatched/mismatched `()[]{}`, unterminated strings, and unterminated `#|`
/// block comments.
pub(super) fn steel_diagnostics(text: &str) -> Vec<Value> {
    let parsed = sexp::parse(text);
    if parsed.errors.is_empty() {
        return Vec::new();
    }
    let buf = crate::buffer::Buffer::new(text);
    parsed
        .errors
        .iter()
        .map(|err| {
            diagnostic(
                buf.byte_to_position(err.span.start),
                buf.byte_to_position(err.span.end),
                &err.message,
            )
        })
        .collect()
}

/// Scheme special forms — syntax, not values, so they aren't in the engine's
/// global table and must be offered for completion separately.
pub(super) const SPECIAL_FORMS: &[&str] = &[
    "define",
    "lambda",
    "let",
    "let*",
    "letrec",
    "if",
    "cond",
    "case",
    "when",
    "unless",
    "begin",
    "set!",
    "quote",
    "quasiquote",
    "unquote",
    "and",
    "or",
    "define-syntax",
    "syntax-rules",
    "require",
    "provide",
    // Steel error handling: a form, not a readable global, so the analyzer's
    // vanilla engine doesn't surface it — list it so `(with-handler …)` (used in
    // the bundled library and configs) isn't flagged "unknown".
    "with-handler",
];

/// The identifier prefix immediately before the LSP position `(line, char)`.
/// The UTF-16 column maps to bytes via the canonical rope conversion.
pub(super) fn prefix_at(text: &str, line: usize, character: usize) -> String {
    let line_str = text.lines().nth(line).unwrap_or("");
    let end = crate::buffer::Buffer::new(line_str).position_to_byte(0, character);
    let mut start = end;
    while let Some(c) = line_str[..start].chars().next_back() {
        if !is_ident_char(c) {
            break;
        }
        start -= c.len_utf8();
    }
    line_str[start..end].to_string()
}

/// Distinct symbols appearing in `text` as code — never words from strings or
/// comments — excluding numbers and other non-identifier atoms.
pub(super) fn collect_identifiers(text: &str) -> HashSet<String> {
    let parsed = sexp::parse(text);
    let mut set = HashSet::new();
    let mut stack: Vec<&Node> = parsed.nodes.iter().collect();
    while let Some(node) = stack.pop() {
        match node.kind {
            Kind::Atom => {
                let name = atom_body(text, node).1;
                if valid_identifier(name) {
                    set.insert(name.to_string());
                }
            }
            Kind::List { .. } => stack.extend(node.children.iter()),
            Kind::Str { .. } => {}
        }
    }
    set
}
