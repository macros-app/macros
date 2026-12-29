#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use sheets::a1::{MAX_COLS, MAX_ROWS, cell_name, col_name, parse_col_name, parse_ref};
use sheets::formula::criteria::{Criterion, Pattern, has_wildcards};
use sheets::formula::decimal::{Dec, Mode as DecMode, round, to_15_digits};
use sheets::grid::cellfmt::{self, CellFmt, CellFormats, NumCode};
use sheets::grid::clipboard::{parse_clipboard_block, parse_tsv_block, to_tsv_block};
use sheets::grid::replace::{Mode as ReplaceMode, Replacer};
use sheets::grid::series::next_in_series;
use sheets::{ErrorKind, Value};

#[derive(Arbitrary, Debug)]
enum FuzzValue {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    Error(u8),
}

impl FuzzValue {
    fn into_value(self) -> Value {
        match self {
            FuzzValue::Empty => Value::Empty,
            FuzzValue::Number(n) if n.is_finite() => Value::Number(n),
            FuzzValue::Number(_) => Value::Empty,
            FuzzValue::Text(s) => {
                let bounded: String = s.chars().take(128).collect();
                Value::Text(bounded.into())
            }
            FuzzValue::Bool(b) => Value::Bool(b),
            FuzzValue::Error(e) => {
                const ERRS: [ErrorKind; 9] = [
                    ErrorKind::Null,
                    ErrorKind::Div0,
                    ErrorKind::Value,
                    ErrorKind::Ref,
                    ErrorKind::Name,
                    ErrorKind::Num,
                    ErrorKind::NA,
                    ErrorKind::Spill,
                    ErrorKind::Calc,
                ];
                Value::Error(ERRS[(e as usize) % ERRS.len()])
            }
        }
    }
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    raw_text: String,
    preferred_delim: u8,
    grid_rows: Vec<Vec<String>>,
    pattern: String,
    target: String,
    find_start: usize,
    criterion_val: FuzzValue,
    cell_val: FuzzValue,
    date1904: bool,
    float_bits: u64,
    round_nd: i32,
    fixed_nd: u8,
    replace_from: String,
    replace_to: String,
    replace_mode: u8,
    series_prev: Option<String>,
    series_cur: String,
    series_n: i64,
    a1_row: usize,
    a1_col: usize,
}

fuzz_target!(|input: FuzzInput| {
    let raw: String = input.raw_text.chars().take(2048).collect();
    let pat_str: String = input.pattern.chars().take(128).collect();
    let target_str: String = input.target.chars().take(256).collect();

    // 1. Clipboard TSV/CSV parsing + exact TSV round-trip.
    let _ = parse_tsv_block(&raw);
    let _ = parse_clipboard_block(&raw, input.preferred_delim);

    let bounded_rows: Vec<Vec<String>> = input
        .grid_rows
        .into_iter()
        .take(16)
        .filter(|r| !r.is_empty())
        .map(|r| {
            r.into_iter()
                .take(16)
                .map(|c| {
                    c.chars()
                        .filter(|&ch| ch != '\r')
                        .take(64)
                        .collect::<String>()
                })
                .collect::<Vec<String>>()
        })
        .collect();
    if !bounded_rows.is_empty() {
        let tsv = to_tsv_block(&bounded_rows);
        let reparsed = parse_tsv_block(&tsv);
        assert_eq!(
            reparsed, bounded_rows,
            "to_tsv_block -> parse_tsv_block round-trip mismatch"
        );
    }

    // 2. Wildcard Pattern & Criterion matching (non-backtracking O(text * pat)).
    let _ = has_wildcards(&pat_str);
    let pat = Pattern::new(&pat_str);
    let _ = pat.matches(&target_str);
    let start = input.find_start % (target_str.chars().count() + 2);
    if let Some(pos) = pat.find(&target_str, start) {
        assert!(pos >= start);
        assert!(pos <= target_str.chars().count());
    }

    let crit = Criterion::parse_with(&input.criterion_val.into_value(), input.date1904);
    let _ = crit.matches(&input.cell_val.into_value());
    let _ = crit.matches_empty();

    // 3. 15-significant-digit Excel decimal rounding.
    let x = f64::from_bits(input.float_bits);
    let dec = Dec::from_f64(x);
    let _ = dec.to_f64();
    let _ = dec.fixed_parts(usize::from(input.fixed_nd % 32));
    for mode in [DecMode::Half, DecMode::Up, DecMode::Down] {
        let r = dec.round(input.round_nd, mode);
        let _ = r.to_f64();
        let _ = round(x, input.round_nd, mode);
    }
    let _ = to_15_digits(x);

    // 4. Find & replace across all modes (`Literal`, `Regexp`, `Raw`).
    let from: String = input.replace_from.chars().take(64).collect();
    let to: String = input.replace_to.chars().take(64).collect();
    let mode = match input.replace_mode % 4 {
        0 => ReplaceMode::Literal,
        1 => ReplaceMode::Regexp,
        2 => ReplaceMode::Raw { first: false },
        _ => ReplaceMode::Raw { first: true },
    };
    if let Ok(replacer) = Replacer::new(&from, &to, mode) {
        let _ = replacer.apply(&target_str);
    }
    let _ = ReplaceMode::parse(&from);

    // 5. Fill-series inference, cell format helpers, and A1 coordinate round-trips.
    let prev = input
        .series_prev
        .map(|s| s.chars().take(64).collect::<String>());
    let cur: String = input.series_cur.chars().take(64).collect();
    let _ = next_in_series(prev.as_deref(), &cur, input.series_n);

    let _ = cellfmt::group_digits(&cur);
    let _ = cellfmt::step_decimals(&cur, true);
    let _ = cellfmt::step_decimals(&cur, false);
    let _ = cellfmt::describe(NumCode::intern(&cur));
    let mut fmts = CellFormats::default();
    let _ = fmts.set(
        0,
        0,
        CellFmt {
            num: NumCode::intern(&cur),
            ..CellFmt::default()
        },
    );

    let _ = parse_col_name(&pat_str);
    let _ = parse_ref(&pat_str);
    let r = input.a1_row % MAX_ROWS;
    let c = input.a1_col % MAX_COLS;
    assert_eq!(parse_col_name(&col_name(c)), Some(c));
    assert_eq!(parse_ref(&cell_name(r, c)), Some((r, c)));
});
