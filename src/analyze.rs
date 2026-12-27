//! Lightweight static analysis of Scheme source over `macros-scheme`'s own `Datum` AST.
//!
//! Two products, both built on one scope model:
//!   * [`bindings_in_scope_at`] — local bindings visible at a byte offset, used
//!     to rank in-scope names first in completion, and
//!   * [`unbound_operators`] — identifiers used in call position that resolve to
//!     no binding or known global (likely typos), used for diagnostics.
//!
//! Both work on the *pre-expansion* AST, so they are deliberately conservative:
//! quoted data is skipped, and the unbound pass bails entirely when the file
//! uses macro-defining or binding constructs it can't model (see [`BAIL_HEADS`]),
//! and only ever flags *alphabetic operator names* — never symbolic operators,
//! never argument-position references. The bias is firmly toward zero false
//! positives: a missed binding only costs a missed warning, never a wrong one.

use std::collections::HashSet;

use macros_scheme::frontend::datum::{Datum, DatumKind};
use macros_scheme::frontend::parser::Parser;

/// List heads whose presence means the file uses syntax we can't model without
/// macro expansion; the unbound pass bails rather than risk false positives.
const BAIL_HEADS: &[&str] = &[
    "define-syntax",
    "syntax-rules",
    "defmacro",
    "require",
    "quasiquote",
    "case",
    "do",
    "match",
    "match-define",
    "define-values",
    "let-values",
    "let*-values",
    "letrec-values",
    "struct",
    "define-struct",
    "define-record-type",
    "parameterize",
    "guard",
    // Clause lists `((a b) body)` read as calls of `a`.
    "case-lambda",
];

/// Identifiers that appear in operator position inside common macros but aren't
/// calls (e.g. `(cond (else …))`).
const CLAUSE_KEYWORDS: &[&str] = &["else"];

fn parse(text: &str) -> Option<Vec<Datum>> {
    Parser::parse(text, "<analyze>").ok()
}

fn ident(datum: &Datum) -> Option<&str> {
    datum.symbol_name()
}

/// Byte `(start, end)` of an expression.
fn byte_span(datum: &Datum) -> (usize, usize) {
    (datum.span.start.offset, datum.span.end.offset)
}

/// Only alphabetic-leading names are flaggable, so symbolic operators (`+`, `=>`,
/// `->foo`) and literals are never reported.
fn is_word(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_alphabetic)
}

fn insert_formals(formals: &Datum, set: &mut HashSet<String>) {
    match &formals.kind {
        DatumKind::Symbol(s) => {
            set.insert(s.name.clone());
        }
        DatumKind::List(items) => {
            for item in items {
                insert_ident(item, set);
            }
        }
        DatumKind::DottedList(head, tail) => {
            for item in head {
                insert_ident(item, set);
            }
            insert_ident(tail, set);
        }
        _ => {}
    }
}

fn insert_define_params(target: &Datum, set: &mut HashSet<String>) {
    match &target.kind {
        DatumKind::List(sig) => {
            for param in sig.iter().skip(1) {
                insert_ident(param, set);
            }
        }
        DatumKind::DottedList(sig, tail) => {
            for param in sig.iter().skip(1) {
                insert_ident(param, set);
            }
            insert_ident(tail, set);
        }
        _ => {}
    }
}

// --- Unbound operator detection --------------------------------------------

/// Identifiers used as the operator of a call that resolve to neither a binding
/// in the file nor a `known` global. Returns `(name, start_byte, end_byte)`.
/// Empty if the source doesn't parse or uses constructs we can't model safely.
pub fn unbound_operators(text: &str, known: &HashSet<String>) -> Vec<(String, usize, usize)> {
    let Some(exprs) = parse(text) else {
        return Vec::new();
    };
    if exprs.iter().any(should_bail) {
        return Vec::new();
    }
    let mut bound = HashSet::new();
    for expr in &exprs {
        collect_bound(expr, &mut bound);
    }
    let mut out = Vec::new();
    for expr in &exprs {
        check_operators(expr, known, &bound, &mut out);
    }
    out
}

/// True if the tree uses a bail-listed head.
fn should_bail(expr: &Datum) -> bool {
    match &expr.kind {
        DatumKind::List(items) => {
            if let Some(head) = items.first().and_then(ident) {
                if head == "quote" {
                    return false;
                }
                if BAIL_HEADS.contains(&head) {
                    return true;
                }
            }
            items.iter().any(should_bail)
        }
        DatumKind::DottedList(head, tail) => head.iter().any(should_bail) || should_bail(tail),
        DatumKind::Vector(items) => items.iter().any(should_bail),
        _ => false,
    }
}

/// Every name bound anywhere in the tree (defines, lambda/let params, let-likes).
/// Intentionally flat and permissive: a name bound in one scope suppresses
/// warnings everywhere, trading recall for a guarantee of no scope-based false
/// positives.
fn collect_bound(expr: &Datum, set: &mut HashSet<String>) {
    match &expr.kind {
        DatumKind::List(items) => {
            let Some(head) = items.first().and_then(ident) else {
                for item in items {
                    collect_bound(item, set);
                }
                return;
            };
            match head {
                "quote" => {}
                "define"
                | "define-command"
                | "define/contract"
                | "define-grid-function"
                | "define-grid-helper" => {
                    if let Some(target) = items.get(1) {
                        insert_formals(target, set);
                    }
                    for body in items.iter().skip(2) {
                        collect_bound(body, set);
                    }
                }
                "define-minor-mode" | "define-globalized-minor-mode" => {
                    if let Some(name) = items.get(1).and_then(ident) {
                        set.insert(name.to_string());
                        set.insert(format!("{name}-map"));
                    }
                    for body in items.iter().skip(2) {
                        collect_bound(body, set);
                    }
                }
                "define-derived-mode" => {
                    if let Some(child) = items.get(1).and_then(ident) {
                        let cmd = if child.ends_with("-mode") {
                            child.to_string()
                        } else {
                            format!("{child}-mode")
                        };
                        set.insert(format!("{cmd}-map"));
                        set.insert(cmd);
                    }
                    for body in items.iter().skip(3) {
                        collect_bound(body, set);
                    }
                }
                "lambda" | "λ" => {
                    if let Some(formals) = items.get(1) {
                        insert_formals(formals, set);
                    }
                    for body in items.iter().skip(2) {
                        collect_bound(body, set);
                    }
                }
                "let" | "let*" | "letrec" | "letrec*" => {
                    collect_let_like_bindings(&items[1..], set);
                    for item in &items[1..] {
                        collect_bound(item, set);
                    }
                }
                _ => {
                    for item in items {
                        collect_bound(item, set);
                    }
                }
            }
        }
        DatumKind::DottedList(head, tail) => {
            for item in head {
                collect_bound(item, set);
            }
            collect_bound(tail, set);
        }
        DatumKind::Vector(items) => {
            for item in items {
                collect_bound(item, set);
            }
        }
        _ => {}
    }
}

/// Extract the binding names of a `let`-family form's arguments (after the head),
/// handling the optional leading name of a named `let`.
fn collect_let_like_bindings(args: &[Datum], set: &mut HashSet<String>) {
    let mut index = 0;
    // Named let: `(let loop (bindings) body)`.
    if let Some(first) = args.first()
        && let Some(name) = ident(first)
    {
        set.insert(name.to_string());
        index = 1;
    }
    if let Some(Datum {
        kind: DatumKind::List(bindings),
        ..
    }) = args.get(index)
    {
        for pair in bindings {
            if let DatumKind::List(pair_items) = &pair.kind
                && let Some(name) = pair_items.first()
            {
                insert_ident(name, set);
            }
        }
    }
}

fn check_operators(
    expr: &Datum,
    known: &HashSet<String>,
    bound: &HashSet<String>,
    out: &mut Vec<(String, usize, usize)>,
) {
    match &expr.kind {
        DatumKind::List(items) => {
            let Some(first) = items.first() else {
                return;
            };
            if let Some(head) = ident(first) {
                match head {
                    "quote" => return,
                    "define"
                    | "define-command"
                    | "define/contract"
                    | "define-grid-function"
                    | "define-grid-helper" => {
                        for body in items.iter().skip(2) {
                            check_operators(body, known, bound, out);
                        }
                        return;
                    }
                    "define-minor-mode" | "define-globalized-minor-mode" => {
                        check_mode_macro_body(&items[2..], known, bound, out);
                        return;
                    }
                    "define-derived-mode" => {
                        if items.len() > 3 {
                            check_mode_macro_body(&items[3..], known, bound, out);
                        }
                        return;
                    }
                    "setq-mode-local" => {
                        for pair in items.iter().skip(2) {
                            if let DatumKind::List(pair_items) = &pair.kind {
                                for val in pair_items.iter().skip(1) {
                                    check_operators(val, known, bound, out);
                                }
                            }
                        }
                        return;
                    }
                    "lambda" | "λ" => {
                        for body in items.iter().skip(2) {
                            check_operators(body, known, bound, out);
                        }
                        return;
                    }
                    "let" | "let*" | "letrec" | "letrec*" => {
                        let mut idx = 1;
                        if items.get(idx).and_then(ident).is_some() {
                            idx += 1;
                        }
                        if let Some(Datum {
                            kind: DatumKind::List(bindings),
                            ..
                        }) = items.get(idx)
                        {
                            for pair in bindings {
                                if let DatumKind::List(pair_items) = &pair.kind {
                                    for val in pair_items.iter().skip(1) {
                                        check_operators(val, known, bound, out);
                                    }
                                }
                            }
                            idx += 1;
                        }
                        for body in items.iter().skip(idx) {
                            check_operators(body, known, bound, out);
                        }
                        return;
                    }
                    "cond" => {
                        for clause in items.iter().skip(1) {
                            if let DatumKind::List(parts) = &clause.kind {
                                for (i, part) in parts.iter().enumerate() {
                                    if i == 0 && ident(part) == Some("else") {
                                        continue;
                                    }
                                    if i == 1 && ident(part) == Some("=>") {
                                        continue;
                                    }
                                    check_operators(part, known, bound, out);
                                }
                            }
                        }
                        return;
                    }
                    "set!" => {
                        for arg in items.iter().skip(2) {
                            check_operators(arg, known, bound, out);
                        }
                        return;
                    }
                    _ => {
                        if is_word(head)
                            && !known.contains(head)
                            && !bound.contains(head)
                            && !CLAUSE_KEYWORDS.contains(&head)
                        {
                            let (start, end) = byte_span(first);
                            out.push((head.to_string(), start, end));
                        }
                    }
                }
                for arg in items.iter().skip(1) {
                    check_operators(arg, known, bound, out);
                }
            } else {
                for item in items {
                    check_operators(item, known, bound, out);
                }
            }
        }
        DatumKind::DottedList(head, tail) => {
            for item in head {
                check_operators(item, known, bound, out);
            }
            check_operators(tail, known, bound, out);
        }
        DatumKind::Vector(items) => {
            for item in items {
                check_operators(item, known, bound, out);
            }
        }
        _ => {}
    }
}

fn check_mode_macro_body(
    rest: &[Datum],
    known: &HashSet<String>,
    bound: &HashSet<String>,
    out: &mut Vec<(String, usize, usize)>,
) {
    let mut i = 0;
    while i < rest.len() {
        if let Some(kw) = ident(&rest[i])
            && kw.starts_with(':')
        {
            // `:keymap` takes an unevaluated literal alist; other keywords take an expression.
            if kw == ":keymap" || kw == ":language" {
                i += 2;
                continue;
            }
            if let Some(val) = rest.get(i + 1) {
                check_operators(val, known, bound, out);
            }
            i += 2;
            continue;
        }
        check_operators(&rest[i], known, bound, out);
        i += 1;
    }
}

// --- Scope-aware completion -------------------------------------------------

/// Names bound and visible at byte offset `cursor`: every top-level define, plus
/// the params / let-bindings of any enclosing form whose body covers the cursor.
pub fn bindings_in_scope_at(text: &str, cursor: usize) -> HashSet<String> {
    let Some(exprs) = parse(text) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for expr in &exprs {
        if let Some(name) = top_define_name(expr) {
            out.insert(name);
        }
        scope_at(expr, cursor, &mut out);
    }
    out
}

/// A file parsed once for repeated scope queries (find-references / rename
/// ask about every occurrence; re-parsing per question was O(n × size)).
pub struct Parsed(Vec<Datum>);

impl Parsed {
    /// `None` when `text` doesn't parse (callers then skip scope checks).
    pub fn new(text: &str) -> Option<Self> {
        parse(text).map(Parsed)
    }

    /// Names bound *locally* at byte offset `cursor` — lambda / define
    /// params, let-family bindings and internal defines of the forms enclosing
    /// it — but not the file's top-level defines. A reference to a top-level
    /// name at a spot where this contains that name is shadowed.
    pub fn local_bindings_at(&self, cursor: usize) -> HashSet<String> {
        local_bindings_in(&self.0, cursor)
    }
}

fn local_bindings_in(exprs: &[Datum], cursor: usize) -> HashSet<String> {
    let mut out = HashSet::new();
    for expr in exprs {
        if !covers(byte_span(expr), cursor) {
            continue;
        }
        if let DatumKind::List(items) = &expr.kind
            && let Some(head) = items.first().and_then(ident)
            && matches!(head, "define" | "define-command" | "define/contract")
        {
            // A top-level define's own name is global; only its params and
            // body bindings are local.
            if let Some(target) = items.get(1)
                && items.iter().skip(2).any(|b| covers(byte_span(b), cursor))
            {
                insert_define_params(target, &mut out);
                scope_in_body(&items[2..], cursor, &mut out);
            }
            continue;
        }
        scope_at(expr, cursor, &mut out);
    }
    out
}

fn top_define_name(expr: &Datum) -> Option<String> {
    let DatumKind::List(items) = &expr.kind else {
        return None;
    };
    let head = items.first().and_then(ident)?;
    match head {
        "define"
        | "define-command"
        | "define/contract"
        | "define-grid-function"
        | "define-grid-helper" => match &items.get(1)?.kind {
            DatumKind::Symbol(s) => Some(s.name.clone()),
            DatumKind::List(sig) => sig.first().and_then(ident).map(str::to_string),
            DatumKind::DottedList(sig, _) => sig.first().and_then(ident).map(str::to_string),
            _ => None,
        },
        "define-minor-mode" | "define-globalized-minor-mode" => {
            items.get(1).and_then(ident).map(str::to_string)
        }
        "define-derived-mode" => {
            let child = items.get(1).and_then(ident)?;
            Some(if child.ends_with("-mode") {
                child.to_string()
            } else {
                format!("{child}-mode")
            })
        }
        _ => None,
    }
}

fn covers((start, end): (usize, usize), cursor: usize) -> bool {
    cursor >= start && cursor <= end
}

fn scope_in_body(body: &[Datum], cursor: usize, out: &mut HashSet<String>) {
    for child in body {
        if let Some(name) = top_define_name(child) {
            out.insert(name);
        }
        if covers(byte_span(child), cursor) {
            scope_at(child, cursor, out);
        }
    }
}

fn scope_at(expr: &Datum, cursor: usize, out: &mut HashSet<String>) {
    if !covers(byte_span(expr), cursor) {
        return;
    }
    let DatumKind::List(items) = &expr.kind else {
        if let DatumKind::DottedList(head, tail) = &expr.kind {
            for item in head {
                scope_at(item, cursor, out);
            }
            scope_at(tail, cursor, out);
        } else if let DatumKind::Vector(items) = &expr.kind {
            for item in items {
                scope_at(item, cursor, out);
            }
        }
        return;
    };
    let Some(head) = items.first().and_then(ident) else {
        for item in items {
            scope_at(item, cursor, out);
        }
        return;
    };
    match head {
        "quote" => {}
        "lambda" | "λ" => {
            if items.iter().skip(2).any(|b| covers(byte_span(b), cursor)) {
                if let Some(formals) = items.get(1) {
                    insert_formals(formals, out);
                }
                scope_in_body(&items[2..], cursor, out);
            }
        }
        "define" | "define-command" | "define/contract" => {
            if let Some(name) = top_define_name(expr) {
                out.insert(name);
            }
            if items.iter().skip(2).any(|b| covers(byte_span(b), cursor)) {
                if let Some(target) = items.get(1) {
                    insert_define_params(target, out);
                }
                scope_in_body(&items[2..], cursor, out);
            }
        }
        "begin" => {
            scope_in_body(&items[1..], cursor, out);
        }
        "let" | "let*" | "letrec" | "letrec*" => {
            let mut idx = 1;
            let mut loop_name = None;
            if head == "let"
                && let Some(name) = items.get(idx).and_then(ident)
            {
                loop_name = Some(name.to_string());
                idx += 1;
            }
            let bindings = match items.get(idx).map(|d| &d.kind) {
                Some(DatumKind::List(b)) => {
                    idx += 1;
                    b.as_slice()
                }
                _ => &[],
            };
            // Check if cursor is inside a binding value expression.
            let in_bindings = bindings.iter().any(|b| covers(byte_span(b), cursor));
            if in_bindings {
                if matches!(head, "letrec" | "letrec*") {
                    for pair in bindings {
                        if let DatumKind::List(pair_items) = &pair.kind
                            && let Some(name) = pair_items.first()
                        {
                            insert_ident(name, out);
                        }
                    }
                }
                for pair in bindings {
                    if let DatumKind::List(pair_items) = &pair.kind {
                        if let Some(val) = pair_items.get(1)
                            && covers(byte_span(val), cursor)
                        {
                            scope_at(val, cursor, out);
                        }
                        if head == "let*"
                            && let Some(name) = pair_items.first()
                        {
                            insert_ident(name, out);
                        }
                    }
                }
            }
            // If cursor is inside the body, all bindings (and loop name) are in scope.
            if items.iter().skip(idx).any(|b| covers(byte_span(b), cursor)) {
                if let Some(ln) = loop_name {
                    out.insert(ln);
                }
                for pair in bindings {
                    if let DatumKind::List(pair_items) = &pair.kind
                        && let Some(name) = pair_items.first()
                    {
                        insert_ident(name, out);
                    }
                }
                scope_in_body(&items[idx..], cursor, out);
            }
        }
        _ => {
            for item in items {
                scope_at(item, cursor, out);
            }
        }
    }
}

fn insert_ident(datum: &Datum, set: &mut HashSet<String>) {
    if let Some(name) = ident(datum) {
        set.insert(name.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(words: &[&str]) -> HashSet<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_unknown_operator_only() {
        // `frobnicate` is neither bound nor known → flagged; `+`, `x`, `f` are not.
        let found = unbound_operators("(define (f x) (frobnicate (+ x 1)))", &known(&["+"]));
        let names: Vec<&str> = found.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, vec!["frobnicate"]);
    }

    #[test]
    fn respects_bindings_and_forward_refs() {
        // `helper` is defined later in the file; using it earlier is fine.
        let src = "(define (a) (helper))\n(define (helper) 1)";
        assert!(unbound_operators(src, &HashSet::new()).is_empty());
        // let-bound operators aren't flagged.
        assert!(unbound_operators("(let ((g (lambda () 1))) (g))", &HashSet::new()).is_empty());
        // cond's `else` is not treated as a call.
        assert!(unbound_operators("(define (f x) (cond (else x)))", &known(&["cond"])).is_empty());
    }

    #[test]
    fn define_command_binds_its_name_and_params() {
        // define-command is a macro (parses as a plain list); the analyzer must
        // still treat its name as bound so calls aren't flagged "unknown" and the
        // name is offered for completion.
        // `define-command` itself is a seeded global (a define-syntax in core.scm).
        let known = known(&["define-command"]);
        let src =
            "(define-command (my-cmd x) (helper x))\n(define-command (helper y) y)\n(my-cmd 1)";
        assert!(
            unbound_operators(src, &known).is_empty(),
            "got {:?}",
            unbound_operators(src, &known)
        );
        // The command name is in scope for completion.
        let scope = bindings_in_scope_at(src, src.len());
        assert!(
            scope.contains("my-cmd"),
            "define-command name in scope: {scope:?}"
        );
        assert!(scope.contains("helper"), "second name in scope: {scope:?}");
    }

    #[test]
    fn bails_on_unmodelable_constructs() {
        // `case` uses datum syntax we don't model — bail rather than misreport.
        assert!(unbound_operators("(case x (1 (mystery)))", &HashSet::new()).is_empty());
        // Quoted data is never analyzed.
        assert!(unbound_operators("(define x '(a b c))", &HashSet::new()).is_empty());
    }

    #[test]
    fn scope_contains_enclosing_bindings() {
        // Cursor inside the body of `(define (f x) (g x))` — byte 16 is within `x)`.
        let src = "(define (f x) (g x))";
        let cursor = src.find("(g x)").unwrap() + 3;
        let scope = bindings_in_scope_at(src, cursor);
        assert!(scope.contains("x"), "params in scope: {scope:?}");
        assert!(scope.contains("f"), "top-level define in scope: {scope:?}");
    }

    #[test]
    fn internal_define_does_not_leak_to_sibling_top_level_functions() {
        let src = "(define x 1)\n(define (f) (define x 2) x)\n(define (g) (+ x 1))";
        let parsed = Parsed::new(src).unwrap();
        let cursor_in_g = src.find("(+ x 1)").unwrap() + 3;
        assert!(
            !parsed.local_bindings_at(cursor_in_g).contains("x"),
            "internal define inside `f` must not shadow top-level `x` in `g`"
        );
        let cursor_in_f = src.rfind(" x)").unwrap() + 1;
        assert!(
            parsed.local_bindings_at(cursor_in_f).contains("x"),
            "internal define inside `f` must remain local inside `f`"
        );
    }

    #[test]
    fn mode_macros_setq_mode_local_and_grid_helpers_produce_no_false_positives() {
        let known = known(&[
            "define-minor-mode",
            "define-derived-mode",
            "setq-mode-local",
            "define-grid-helper",
            "define-grid-function",
            "*",
        ]);
        let src = r#"
(define-minor-mode my-minor "Doc" :lighter " M" :keymap (("C-c m" some-cmd)))
(my-minor 1)
(define-derived-mode my-lang fundamental-mode "Doc" :language scheme :keymap (("C-c l" some-cmd)))
(my-lang-mode)
(setq-mode-local my-lang (custom-opt 42))
(define-grid-helper (dbl x) (* x 2))
(define-grid-function (QUAD x) (dbl (dbl x)))
(dbl 3)
"#;
        assert!(
            unbound_operators(src, &known).is_empty(),
            "unexpected warnings: {:?}",
            unbound_operators(src, &known)
        );
        let scope = bindings_in_scope_at(src, src.len());
        assert!(scope.contains("my-minor"));
        assert!(scope.contains("my-lang-mode"));
        assert!(scope.contains("dbl"));
        assert!(scope.contains("QUAD"));
    }
}
