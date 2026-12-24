//! Column sort key extraction and value ordering for [`super::model::Workbook`].

use std::cmp::Ordering;

use super::cell::CellRef;
use super::intern::StringPool;

/// How a sort compares a column's values (org-table's `C-c ^` choices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKind {
    /// By the column's inferred type: numbers by value, everything else as text.
    Auto,
    /// As text, whatever the column looks like.
    Alpha,
    /// By numeric value; values that aren't numbers sort after the numbers.
    Numeric,
    /// By date/time (`2024-03-01`, `2024-03-01 14:30`, `3/1/2024`); values
    /// that aren't dates sort after them.
    Time,
}

/// Sort key for one cell.
pub(super) enum Key<'a> {
    Num(f64),
    Text(&'a str, Option<u32>),
    Empty,
}

impl<'a> Key<'a> {
    pub(super) fn of(
        cell: &'a CellRef,
        source: &'a str,
        pool: &'a StringPool,
        kind: SortKind,
    ) -> Key<'a> {
        if cell.is_empty() {
            return Key::Empty;
        }
        let s = cell.get(source, pool);
        let num = match kind {
            SortKind::Numeric => super::infer::cell_number(s),
            SortKind::Time => time_key(s),
            SortKind::Auto | SortKind::Alpha => None,
        };
        match num {
            Some(v) => Key::Num(v),
            None => Key::Text(s, cell.interned_id()),
        }
    }
}

/// A date/time as a sortable number `YYYYMMDD.hhmmss`, for ISO dates (with an
/// optional `T`/space time) and `M/D/YYYY` / `D.M.YYYY` short dates.
pub fn time_key(s: &str) -> Option<f64> {
    let s = s.trim();
    let num = |t: &str| t.parse::<u32>().ok();
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let (y, m, d) = if date.len() >= 10 && matches!(date.as_bytes()[4], b'-' | b'/') {
        let sep = date.as_bytes()[4] as char;
        let mut it = date.split(sep);
        (num(it.next()?)?, num(it.next()?)?, num(it.next()?)?)
    } else {
        let sep = if date.contains('/') { '/' } else { '.' };
        let parts: Vec<&str> = date.split(sep).collect();
        let [a, b, y] = parts[..] else {
            return None;
        };
        let y = num(y)?;
        let y = if y < 100 { 2000 + y } else { y };
        // US order for `/`, European for `.`.
        if sep == '/' {
            (y, num(a)?, num(b)?)
        } else {
            (y, num(b)?, num(a)?)
        }
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut hms = 0f64;
    if !time.is_empty() {
        let clock: String = time
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ':')
            .collect();
        let mut parts = clock.split(':').map(|p| p.parse::<u32>().unwrap_or(0));
        let (h, mi, se) = (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        );
        // Out-of-range clock parts aren't a time (and would overflow).
        if h > 99 || mi > 59 || se > 60 {
            return None;
        }
        hms = f64::from(h * 10_000 + mi * 100 + se) / 1_000_000.0;
    }
    // In f64: a year as large as a u32 holds would overflow `y * 10_000`.
    Some(f64::from(y) * 10_000.0 + f64::from(m * 100 + d) + hms)
}

/// Numbers before text; empty cells last in either direction (as Excel does).
pub(super) fn compare_keys(a: &Key, b: &Key, descending: bool) -> Ordering {
    let ord = match (a, b) {
        (Key::Empty, Key::Empty) => return Ordering::Equal,
        (Key::Empty, _) => return Ordering::Greater,
        (_, Key::Empty) => return Ordering::Less,
        (Key::Num(x), Key::Num(y)) => x.total_cmp(y),
        (Key::Num(_), Key::Text(..)) => Ordering::Less,
        (Key::Text(..), Key::Num(_)) => Ordering::Greater,
        (Key::Text(x, ix), Key::Text(y, iy)) => {
            if ix.is_some() && ix == iy {
                Ordering::Equal
            } else {
                x.cmp(y)
            }
        }
    };
    if descending { ord.reverse() } else { ord }
}
