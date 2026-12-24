//! Editor-assist scanning for formulas: function arity, reference spans,
//! call-context hints, and completion word extraction.

use std::sync::Arc;

use super::ast::{Area, Ref};
use super::func;
use super::parse::{Lexer, Tok, split_cell, split_col, split_row};

/// `(min, max)` argument counts for a known function — built-in, or one of
/// the evaluator's own forms. `None` for unknown names (they parse, and
/// evaluate to `#NAME?` unless a Scheme function of that name exists).
pub fn arity(name: &str) -> Option<(usize, usize)> {
    if let Some(f) = func::lookup(name) {
        return Some((f.min_args, f.max_args));
    }
    func::special(name)
}

/// The references in formula text as typed so far (it needn't parse yet):
/// each one's byte span in `text` and what it covers. For colouring
/// references while a formula is edited, and point mode.
pub fn ref_spans(text: &str) -> Vec<(std::ops::Range<usize>, Ref)> {
    let body = text.strip_prefix('=').unwrap_or(text);
    let offset = text.len() - body.len();
    let Ok(toks) = (Lexer { src: body, pos: 0 }).tokens() else {
        return Vec::new();
    };
    // Each token's end: a word ends after its text; a sheet prefix runs on.
    let end_of = |i: usize| -> usize {
        match &toks[i].1 {
            Tok::Word(w) => toks[i].0 + w.len(),
            Tok::Num(_) => toks.get(i + 1).map_or(body.len(), |t| t.0),
            _ => toks[i].0 + 1,
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let start = toks[i].0;
        let (sheet, j) = match &toks[i].1 {
            Tok::Sheet(name) => (Some(Arc::from(name.as_str())), i + 1),
            _ => (None, i),
        };
        let Some((_, Tok::Word(w))) = toks.get(j) else {
            i += 1;
            continue;
        };
        // A function name isn't a reference.
        if matches!(toks.get(j + 1), Some((_, Tok::LParen))) {
            i = j + 1;
            continue;
        }
        let colon = matches!(toks.get(j + 1), Some((_, Tok::Colon)));
        let second = toks.get(j + 2).and_then(|(_, t)| match t {
            Tok::Word(w) => Some(w.clone()),
            Tok::Num(n) if n.fract() == 0.0 && *n >= 1.0 => Some(format!("{n}")),
            _ => None,
        });
        let area = match (split_cell(w), colon, second.as_deref()) {
            (Some((r0, c0)), true, Some(w2)) => {
                split_cell(w2).map(|(r1, c1)| (Area::Range { r0, c0, r1, c1 }, j + 2))
            }
            (Some((row, col)), _, _) => Some((Area::Cell { row, col }, j)),
            (None, true, Some(w2)) => {
                match (split_col(w), split_col(w2), split_row(w), split_row(w2)) {
                    (Some(c0), Some(c1), _, _) => Some((Area::Cols { c0, c1 }, j + 2)),
                    (_, _, Some(r0), Some(r1)) => Some((Area::Rows { r0, r1 }, j + 2)),
                    _ => None,
                }
            }
            _ => None,
        };
        match area {
            Some((area, last)) => {
                out.push((offset + start..offset + end_of(last), Ref { sheet, area }));
                i = last + 1;
            }
            None => i = j + 1,
        }
    }
    out
}

/// The function call the caret at byte `caret` is inside, and which of its
/// arguments (0-based) — for the signature hint. Skips text in quotes and
/// array braces. `None` outside any call.
pub fn call_context(text: &str, caret: usize) -> Option<(String, usize)> {
    let before = text.get(..caret)?;
    // Walk back over the text, tracking nesting, to the innermost open `(`.
    let mut stack: Vec<(usize, usize)> = Vec::new(); // (paren byte, commas)
    let mut in_str = false;
    let mut in_sheet = false; // inside a `'quoted sheet'` name
    let mut braces = 0usize;
    for (i, ch) in before.char_indices() {
        match ch {
            '"' if !in_sheet => in_str = !in_str,
            '\'' if !in_str => in_sheet = !in_sheet,
            _ if in_str || in_sheet => {}
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            '(' => stack.push((i, 0)),
            ')' => {
                stack.pop();
            }
            ',' if braces == 0 => {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
            }
            _ => {}
        }
    }
    let &(paren, commas) = stack.last()?;
    let name_start = before[..paren]
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '.' || *c == '_')
        .last()
        .map(|(i, _)| i)?;
    let name = &before[name_start..paren];
    name.starts_with(|c: char| c.is_alphabetic())
        .then(|| (name.to_ascii_uppercase(), commas))
}

/// The partial identifier ending at byte `caret` (`=SU|` → `SU`), when it
/// could be the start of a function name, with its start offset.
pub fn word_before(text: &str, caret: usize) -> Option<(usize, &str)> {
    let before = text.get(..caret)?;
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '.' || *c == '_')
        .last()
        .map(|(i, _)| i)?;
    let word = &before[start..];
    let prev = before[..start].chars().next_back();
    // Not a function name: text inside a string or a quoted sheet name, or
    // the column after `:` in a range (`A:A`).
    (word.starts_with(|c: char| c.is_alphabetic())
        && prev.is_none_or(|c| !matches!(c, '"' | '!' | '$' | '\'' | ':'))
        && !inside_quotes(&before[..start]))
    .then_some((start, word))
}

/// Whether `text` ends inside an open `"string"` or `'sheet name'`.
fn inside_quotes(text: &str) -> bool {
    let (mut in_str, mut in_sheet) = (false, false);
    for ch in text.chars() {
        match ch {
            '"' if !in_sheet => in_str = !in_str,
            '\'' if !in_str => in_sheet = !in_sheet,
            _ => {}
        }
    }
    in_str || in_sheet
}
