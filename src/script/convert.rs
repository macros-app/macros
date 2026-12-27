use macros_scheme::{FromSchemeVal, SchemeError, SchemeResult, SchemeValue};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher};

use super::*;

/// Parse a list of `(line-number face-name)` pairs for `render-buffer`.
pub(crate) fn parse_line_faces(value: &SchemeValue) -> Vec<(usize, String)> {
    let Some(items) = steel_list_iter(value) else {
        return Vec::new();
    };
    items
        .filter_map(|item| {
            let mut pair = steel_list_iter(item)?;
            let line = match pair.next()? {
                SchemeValue::Int(n) => (*n).max(0) as usize,
                _ => return None,
            };
            Some((line, steel_string(pair.next()?)?))
        })
        .collect()
}

/// Parse a list of `(key label command)` rows for `transient`.
pub(crate) fn parse_transient_item(item: &SchemeValue) -> Option<TransientItem> {
    let mut row = steel_list_iter(item)?;
    Some(TransientItem {
        key: steel_string(row.next()?)?,
        label: steel_string(row.next()?)?,
        command: steel_string(row.next()?)?,
    })
}

/// Parse `transient`'s rows argument into columns. Two accepted shapes:
///   flat:    `(list (k l c) (k l c) …)`            → one untitled column
///   grouped: `(list (title (k l c) …) (title …))`  → titled columns
/// A group is recognised by its second element being a list (a row) rather than
/// a string (a key), so the two forms are unambiguous.
pub(crate) fn parse_transient_columns(value: &SchemeValue) -> Vec<TransientColumn> {
    let elements = steel_list(value).unwrap_or_default();
    let grouped = elements
        .first()
        .and_then(steel_list)
        .and_then(|first| first.get(1).map(|second| steel_list(second).is_some()))
        .unwrap_or(false);
    if !grouped {
        return vec![TransientColumn {
            title: None,
            rows: elements.iter().filter_map(parse_transient_item).collect(),
        }];
    }
    elements
        .iter()
        .filter_map(|group| {
            let group = steel_list(group)?;
            let title = steel_string(group.first()?);
            let rows = group
                .iter()
                .skip(1)
                .filter_map(parse_transient_item)
                .collect();
            Some(TransientColumn { title, rows })
        })
        .collect()
}

/// A callback argument: the *name* of a Scheme function, accepted as a
/// "name" string or a 'name symbol (the canonical config form) — the same
/// coercion as [`steel_string`]. `#f`, void and `'()` mean "no callback"
/// (`""`). Anything else — notably a lambda, which used to be dropped without
/// a word, so its output silently went nowhere — is a conversion error that
/// says how to pass one (`callback->name` wraps a closure).
pub(crate) struct Callback(pub(crate) String);

impl FromSchemeVal for Callback {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        if let Some(name) = steel_string(val) {
            return Ok(Callback(name));
        }
        match val {
            SchemeValue::Bool(false) | SchemeValue::Void | SchemeValue::Nil => {
                Ok(Callback(String::new()))
            }
            SchemeValue::List(l) if l.is_empty() => Ok(Callback(String::new())),
            _ => Err(SchemeError::ffi(format!(
                "expected a callback name ('my-fn or \"my-fn\"), found: {val} \
                 (wrap a lambda with callback->name)"
            ))),
        }
    }
}

/// An optional callback name: like [`Callback`], collapsing empty/false to `None`.
pub(crate) struct OptCallback(pub(crate) Option<String>);

impl FromSchemeVal for OptCallback {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Callback::from_scheme_val(val).map(|Callback(s)| OptCallback((!s.is_empty()).then_some(s)))
    }
}

/// A buffer byte position (accepts signed Scheme ints and clamps negative to 0).
pub(crate) struct Pos(pub(crate) usize);

impl FromSchemeVal for Pos {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        match val {
            SchemeValue::Int(n) => Ok(Pos(scheme_pos(*n as isize))),
            _ => Err(SchemeError::ffi(format!(
                "expected an integer position, found: {val}"
            ))),
        }
    }
}

/// An optional floating-point number coerced from Int/Float/Rational (`None` otherwise).
pub(crate) struct OptNum(pub(crate) Option<f64>);

impl FromSchemeVal for OptNum {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Ok(OptNum(steel_f64(val)))
    }
}

/// A list-of-strings argument; anything in it that isn't a string (or
/// symbol) is dropped, and a non-list is the empty list — the
/// [`steel_string_list`] coercion, so it never fails to convert.
pub(crate) struct StringList(pub(crate) Vec<String>);

impl FromSchemeVal for StringList {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Ok(StringList(steel_string_list(val)))
    }
}

/// A name argument given as a string or a symbol; any other value is taken
/// as its printed form (so a bad argument reaches the editor, which reports
/// it, instead of failing to type-check).
pub(crate) struct Name(pub(crate) String);

impl FromSchemeVal for Name {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        Ok(Name(steel_string(val).unwrap_or_else(|| val.to_string())))
    }
}

/// Range-checked integer argument converter.
fn int_in_range(val: &SchemeValue, what: &str, max: u64) -> SchemeResult<u64> {
    match val {
        SchemeValue::Int(n) if *n >= 0 && (*n as u64) <= max => Ok(*n as u64),
        _ => Err(SchemeError::ffi(format!(
            "expected {what} (0..={max}), found: {val}"
        ))),
    }
}

/// A TCP/UDP port argument: an integer in `0..=65535`.
pub(crate) struct Port(pub(crate) u16);

impl FromSchemeVal for Port {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        int_in_range(val, "a port", u16::MAX as u64).map(|n| Port(n as u16))
    }
}

/// A non-negative integer argument (a count, size or timeout).
pub(crate) struct NonNeg(pub(crate) usize);

impl FromSchemeVal for NonNeg {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        int_in_range(val, "a non-negative integer", isize::MAX as u64).map(|n| NonNeg(n as usize))
    }
}

/// A non-negative integer argument that the primitive needs as a `u64` (an
/// id or a duration).
pub(crate) struct NonNeg64(pub(crate) u64);

impl FromSchemeVal for NonNeg64 {
    fn from_scheme_val(val: &SchemeValue) -> SchemeResult<Self> {
        int_in_range(val, "a non-negative integer", i64::MAX as u64).map(NonNeg64)
    }
}

pub(crate) fn steel_string(value: &SchemeValue) -> Option<String> {
    match value {
        SchemeValue::String(s) | SchemeValue::Symbol(s) => Some(s.clone()),
        _ => None,
    }
}

// --- grid argument converters (the `grid-*` primitives) ---------------------

/// A value Scheme writes into a cell, as the cell's text: a string as is,
/// a number in its shortest form, a boolean as `TRUE`/`FALSE`; anything
/// else can't go in a cell.
pub(crate) fn steel_cell_text(v: &SchemeValue) -> Option<String> {
    match v {
        SchemeValue::String(s) => Some(s.clone()),
        SchemeValue::Int(i) => Some(i.to_string()),
        SchemeValue::BigInt(b) => Some(b.to_string()),
        SchemeValue::Float(n) if n.is_finite() => Some(n.to_string()),
        SchemeValue::Rational(r) => {
            let f = r.to_f64();
            f.is_finite().then(|| f.to_string())
        }
        SchemeValue::Bool(b) => Some((if *b { "TRUE" } else { "FALSE" }).to_string()),
        _ => None,
    }
}

/// A rule/filter value from Scheme as text: numbers print plainly, booleans as
/// `TRUE`/`FALSE` (matching [`steel_cell_text`]), strings and symbols as
/// themselves.
pub(crate) fn steel_value_text(v: &SchemeValue) -> String {
    match v {
        SchemeValue::Int(i) => i.to_string(),
        SchemeValue::BigInt(b) => b.to_string(),
        SchemeValue::Float(n) if n.is_finite() => n.to_string(),
        SchemeValue::Rational(r) => {
            let f = r.to_f64();
            if f.is_finite() {
                f.to_string()
            } else {
                String::new()
            }
        }
        SchemeValue::Bool(b) => (if *b { "TRUE" } else { "FALSE" }).to_string(),
        other => steel_name(other),
    }
}

/// A 0-based row/column index from Scheme (a non-negative integer).
pub(crate) fn steel_index(v: &SchemeValue) -> Option<usize> {
    match v {
        SchemeValue::Int(i) if *i >= 0 => Some(*i as usize),
        _ => None,
    }
}

/// A column from Scheme: a 0-based index or a column name (`"C"`, `'AA`).
/// `#f` (and anything else) is `None` — "every column" where that's allowed.
pub(crate) fn steel_col(v: &SchemeValue) -> Option<usize> {
    match v {
        SchemeValue::String(s) | SchemeValue::Symbol(s) => sheets::grid::view::parse_col_name(s),
        other => steel_index(other),
    }
}

/// A palette color argument: `#f`, `""` or `none` is no color; an unknown
/// name comes back as the second value, to be reported.
pub(crate) fn steel_palette_color(v: &SchemeValue) -> (Option<u8>, Option<String>) {
    if matches!(v, SchemeValue::Bool(false)) {
        return (None, None);
    }
    let name = steel_name(v);
    if name.is_empty() || name.eq_ignore_ascii_case("none") {
        return (None, None);
    }
    match sheets::grid::cellfmt::color_index(&name) {
        Some(i) => (Some(i), None),
        None => (None, Some(name)),
    }
}

/// A face, operator, or function name given as a string or a symbol.
pub(crate) fn steel_name(v: &SchemeValue) -> String {
    steel_string(v).unwrap_or_default()
}

/// Convert a value passed to `(set-option …)` into an untyped [`OptionValue`].
/// Numbers, booleans, strings, and symbols map to the matching variant; lists
/// and hashes are preserved structurally (recursing into their contents) so
/// packages can store an array/object of config; any other value stringifies.
/// The real coercion to the option's declared type happens later in
/// `Settings::set`.
pub(crate) fn option_from_steelval(value: &SchemeValue) -> crate::settings::OptionValue {
    use crate::settings::OptionValue;
    match value {
        SchemeValue::Bool(b) => OptionValue::Bool(*b),
        SchemeValue::Int(i) => OptionValue::Int(*i),
        SchemeValue::Float(f) => OptionValue::Float(*f),
        SchemeValue::Rational(r) if r.to_f64().is_finite() => OptionValue::Float(r.to_f64()),
        SchemeValue::BigInt(b) if b.to_f64().is_finite() => OptionValue::Float(b.to_f64()),
        SchemeValue::String(s) => OptionValue::Str(s.clone()),
        SchemeValue::Symbol(s) => OptionValue::Symbol(s.clone()),
        // Structured values round-trip: a list stays a list, a hash stays a
        // hash. Elements/keys/values recurse, so nested config (an array of
        // account objects, say) survives set-option → get-option intact.
        SchemeValue::Nil => OptionValue::List(Vec::new()),
        SchemeValue::List(l) => OptionValue::List(l.iter().map(option_from_steelval).collect()),
        SchemeValue::HashMap(h) => OptionValue::Map(
            h.iter()
                .map(|(k, v)| (option_from_steelval(k), option_from_steelval(v)))
                .collect(),
        ),
        other => match crate::authinfo::secret_ref_of(other) {
            Some(r) => OptionValue::Secret(r),
            None => OptionValue::Str(other.to_string()),
        },
    }
}

/// Convert a stored [`OptionValue`] back into a Scheme value for `(get-option …)`.
pub(crate) fn option_to_steelval(v: &crate::settings::OptionValue) -> SchemeValue {
    use crate::settings::OptionValue;
    match v {
        OptionValue::Bool(b) => SchemeValue::Bool(*b),
        OptionValue::Int(i) => SchemeValue::Int(*i),
        OptionValue::Float(f) => SchemeValue::Float(*f),
        OptionValue::Str(s) => SchemeValue::String(s.clone()),
        OptionValue::Symbol(s) => SchemeValue::Symbol(s.clone()),
        OptionValue::List(items) => {
            SchemeValue::List(items.iter().map(option_to_steelval).collect())
        }
        OptionValue::Map(pairs) => {
            #[allow(clippy::mutable_key_type)]
            let map: std::collections::HashMap<SchemeValue, SchemeValue> = pairs
                .iter()
                .map(|(k, v)| (option_to_steelval(k), option_to_steelval(v)))
                .collect();
            SchemeValue::HashMap(map)
        }
        // Nested references stay references; only a top-level `get-option`
        // resolves (see `get-option`).
        OptionValue::Secret(r) => SchemeValue::custom(r.clone()),
    }
}

/// A number from Scheme as `f64`: ints, floats, bigints, and exact rationals alike.
pub(crate) fn steel_f64(value: &SchemeValue) -> Option<f64> {
    value.as_f64()
}

/// Zero-allocation borrowing iterator over a Scheme list value (`Nil` or `List`).
pub(crate) fn steel_list_iter(value: &SchemeValue) -> Option<std::slice::Iter<'_, SchemeValue>> {
    value.as_list().map(|s| s.iter())
}

pub(crate) fn steel_list(value: &SchemeValue) -> Option<Vec<SchemeValue>> {
    value.as_list().map(|s| s.to_vec())
}

/// Rank `candidates` against `pattern` with nucleo (best first), dropping
/// non-matches. An empty pattern keeps the list as-is. The matcher matches Helm's
/// own (`HelmSession::refilter`), so a Scheme filter ranks identically to a native source.
pub(crate) fn fuzzy_rank(pattern: &str, candidates: &[String]) -> Vec<String> {
    if pattern.is_empty() {
        return candidates.to_vec();
    }
    thread_local! {
        static MATCHER: std::cell::RefCell<Matcher> =
            std::cell::RefCell::new(Matcher::new(Config::DEFAULT));
    }
    let parsed = Pattern::parse(pattern, CaseMatching::Smart, Normalization::Smart);
    MATCHER.with(|m| {
        let mut matcher = m.borrow_mut();
        parsed
            .match_list(candidates.iter(), &mut matcher)
            .into_iter()
            .map(|(c, _score)| c.clone())
            .collect()
    })
}

/// A list of strings (anything that isn't a string is dropped).
pub(crate) fn steel_string_list(value: &SchemeValue) -> Vec<String> {
    steel_list_iter(value)
        .map(|items| items.filter_map(steel_string).collect())
        .unwrap_or_default()
}

/// A buffer position from Scheme. Negative clamps to 0 (the high side is
/// clamped against the live buffer by the editor).
pub(crate) fn scheme_pos(n: isize) -> usize {
    n.max(0) as usize
}

/// A list of non-negative integers (anything else dropped). Used by
/// `(set-selections …)` to read its flat anchor/head offset list.
pub(crate) fn steel_usize_list(value: &SchemeValue) -> Vec<usize> {
    steel_list_iter(value)
        .map(|items| {
            items
                .filter_map(|v| match v {
                    SchemeValue::Int(i) if *i >= 0 => Some(*i as usize),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A list of completion candidates, each either a bare string or a
/// `(candidate annotation)` pair (the marginalia form). Non-conforming entries
/// are dropped.
pub(crate) fn steel_candidate_list(value: &SchemeValue) -> Vec<(String, Option<String>)> {
    steel_list_iter(value)
        .map(|items| items.filter_map(steel_candidate).collect())
        .unwrap_or_default()
}

/// Recognize the `(raw "fn")` source form: a list whose head is the symbol
/// `raw` and whose second element is a Scheme fn name. Returns that name. Used to
/// tag a self-filtered dynamic Helm source; anything else parses as static
/// candidates. The head must be a *symbol* so a candidate list whose first entry
/// happens to be the string `"raw"` is not misread.
pub(crate) fn steel_raw_dynamic(value: &SchemeValue) -> Option<String> {
    let mut items = steel_list_iter(value)?;
    match items.next()? {
        SchemeValue::Symbol(s) if s.as_str() == "raw" => steel_string(items.next()?),
        _ => None,
    }
}

/// One candidate: a string `"cand"`, or a `(cand)` / `(cand annotation)` list.
pub(crate) fn steel_candidate(value: &SchemeValue) -> Option<(String, Option<String>)> {
    if let Some(s) = steel_string(value) {
        return Some((s, None));
    }
    let mut pair = steel_list_iter(value)?;
    let cand = steel_string(pair.next()?)?;
    let annotation = pair.next().and_then(steel_string);
    Some((cand, annotation))
}

/// Parse a CAPF function's return value into `(start, end, items)`. Accepted
/// shapes: a flat candidate list `((cand …))` (keeping the default range), or
/// `(start end candidate-list)` to also override the replaced byte range.
pub(crate) fn parse_capf_result(
    value: &SchemeValue,
    default_start: usize,
    default_end: usize,
) -> (usize, usize, Vec<(String, Option<String>)>) {
    // `(start end candidate-list)` — integers in the first two slots.
    if let Some(mut items) = steel_list_iter(value)
        && let (Some(SchemeValue::Int(s)), Some(SchemeValue::Int(e)), Some(cands)) =
            (items.next(), items.next(), items.next())
    {
        return (
            (*s).max(0) as usize,
            (*e).max(0) as usize,
            steel_candidate_list(cands),
        );
    }
    // Otherwise treat the whole value as a flat candidate list.
    (default_start, default_end, steel_candidate_list(value))
}

/// Parse `(helm …)` / `(helm-from …)`'s sources argument: a list of specs.
pub(crate) fn parse_helm_sources(sources: &SchemeValue) -> Vec<HelmSourceSpec> {
    steel_list_iter(sources)
        .map(|items| items.filter_map(parse_helm_source).collect())
        .unwrap_or_default()
}

/// Parse one `(name candidates actions)` source spec.
///   * `candidates` — a list (static) or a string/symbol (a dynamic fn name).
///   * `actions` — a string/symbol (single action) or a list of `(label fn)`.
pub(crate) fn parse_helm_source(value: &SchemeValue) -> Option<HelmSourceSpec> {
    let items = steel_list(value)?;
    let name = steel_string(items.first()?)?;

    let candidates = match items.get(1)? {
        // `(raw "fn")` — a self-filtered dynamic source (leading `raw` symbol);
        // otherwise a plain list is static candidates.
        list @ (SchemeValue::Nil | SchemeValue::List(_)) => match steel_raw_dynamic(list) {
            Some(function) => HelmCandidates::DynamicRaw(function),
            None => HelmCandidates::Static(steel_candidate_list(list)),
        },
        other => HelmCandidates::Dynamic(steel_string(other)?),
    };

    let actions = match items.get(2)? {
        SchemeValue::Nil | SchemeValue::List(_) => steel_list(items.get(2)?)?
            .iter()
            .filter_map(|pair| {
                let pair = steel_list(pair)?;
                Some((steel_string(pair.first()?)?, steel_string(pair.get(1)?)?))
            })
            .collect(),
        single => vec![("default".to_string(), steel_string(single)?)],
    };
    if actions.is_empty() {
        return None;
    }

    // Optional 4th element: a preview fn name.
    let preview = items.get(3).and_then(steel_string);
    // Optional 5th element: an associated workspace tab group id.
    let tab_group_id = items.get(4).and_then(steel_index).map(|id| id as u64);

    Some(HelmSourceSpec {
        name,
        candidates,
        actions,
        preview,
        tab_group_id,
    })
}

/// Format a Scheme value for the echo area, treating void as "no value".
pub(crate) fn format_value(value: &SchemeValue) -> Option<String> {
    match value {
        SchemeValue::Void => None,
        other => Some(other.to_string()),
    }
}

/// A Steel string literal for `s` (quotes, backslashes, newlines, tabs and
/// carriage returns escaped), for splicing text into generated Scheme source.
/// The one escaper: `format!("{:?}")` is not it — Rust's debug escapes
/// (`\u{200b}`, `\0`) aren't Steel syntax.
pub(crate) fn steel_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// SteelErr's Display is "Error: <Kind>: <message>". Drop the redundant
/// "Error: " label and the internal "<Kind>: " category token (e.g.
/// `FreeIdentifier`, `ConversionError`) so callers can apply their own single
/// "error: " prefix without it stacking up into
/// "error: Error: FreeIdentifier: ...".
pub(crate) fn steel_error_string(err: &impl std::fmt::Display) -> String {
    let s = err.to_string();
    let s = s.strip_prefix("Error: ").unwrap_or(&s);
    // The kind is a single token with no spaces; only strip it when it matches
    // that shape so a real message containing a colon is never truncated.
    if let Some((kind, rest)) = s.split_once(": ")
        && !kind.is_empty()
        && kind.chars().all(|c| c.is_alphanumeric())
    {
        return rest.to_string();
    }
    s.to_string()
}

#[cfg(test)]
mod option_roundtrip_tests {
    use super::*;
    use crate::settings::OptionValue;

    // A list of hashes with symbol keys — the email-accounts shape — survives
    // option_from_steelval → option_to_steelval byte-for-byte.
    #[test]
    #[allow(clippy::mutable_key_type)]
    fn list_of_hashes_roundtrips() {
        let mut hm: std::collections::HashMap<SchemeValue, SchemeValue> =
            std::collections::HashMap::new();
        hm.insert(
            SchemeValue::Symbol("name".into()),
            SchemeValue::String("kyle@x".into()),
        );
        hm.insert(
            SchemeValue::Symbol("method".into()),
            SchemeValue::String("oauth".into()),
        );
        let original = SchemeValue::List(vec![SchemeValue::HashMap(hm)]);

        // → OptionValue (what set-option stores) → SchemeValue (what get-option returns)
        let stored = option_from_steelval(&original);
        assert!(
            matches!(stored, OptionValue::List(_)),
            "not a list: {stored:?}"
        );
        let back = option_to_steelval(&stored);

        // The element is still a hash with the SYMBOL keys intact (not decayed
        // to strings) and the right values.
        let SchemeValue::List(items) = back else {
            panic!("not a list")
        };
        let Some(SchemeValue::HashMap(h)) = items.first() else {
            panic!("no hash")
        };
        let name = h.get(&SchemeValue::Symbol("name".into()));
        assert!(
            matches!(name, Some(SchemeValue::String(s)) if s.as_str() == "kyle@x"),
            "name key lost: {name:?}"
        );
        let method = h.get(&SchemeValue::Symbol("method".into()));
        assert!(matches!(method, Some(SchemeValue::String(s)) if s.as_str() == "oauth"));
    }

    #[test]
    fn scalars_unchanged() {
        // Existing scalar options behave exactly as before.
        assert!(matches!(
            option_from_steelval(&SchemeValue::Bool(true)),
            OptionValue::Bool(true)
        ));
        assert!(matches!(
            option_from_steelval(&SchemeValue::String("x".into())),
            OptionValue::Str(s) if s == "x"
        ));
        // A bare symbol now round-trips as a symbol (was: coerced to string).
        let sym = option_from_steelval(&SchemeValue::Symbol("foo".into()));
        assert!(matches!(option_to_steelval(&sym), SchemeValue::Symbol(s) if s.as_str() == "foo"));
    }
}
