#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use sheets::{WriteCell, XRow, XStyle, XValue};

#[derive(Arbitrary, Debug)]
enum FuzzValue {
    Number(f64),
    Text(String),
    Bool(bool),
    Error(u8),
    Empty,
}

#[derive(Arbitrary, Debug)]
struct FuzzStyle {
    bold: bool,
    color: Option<u32>,
    fill: Option<u32>,
    num_fmt: Option<String>,
    wrap: bool,
}

#[derive(Arbitrary, Debug)]
struct FuzzCell {
    row: u8,
    col: u8,
    value: FuzzValue,
    formula: Option<String>,
    style: Option<FuzzStyle>,
}

#[derive(Arbitrary, Debug)]
struct FuzzRow {
    row: u8,
    height_pt: f64,
}

#[derive(Arbitrary, Debug)]
struct FuzzSheet {
    name: String,
    cells: Vec<FuzzCell>,
    rows: Vec<FuzzRow>,
}

#[derive(Arbitrary, Debug)]
struct FuzzBook {
    date1904: bool,
    sheets: Vec<FuzzSheet>,
}

const EXCEL_ERRORS: [&str; 9] = [
    "#NULL!", "#DIV/0!", "#VALUE!", "#REF!", "#NAME?", "#NUM!", "#N/A", "#SPILL!", "#CALC!",
];

fn sanitize_sheet_name(raw: &str, idx: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':' | '\0'))
        .filter(|c| !c.is_control())
        .take(28)
        .collect();
    let trimmed = cleaned.trim().trim_matches('\'');
    if trimmed.is_empty() {
        format!("Sheet{}", idx + 1)
    } else {
        trimmed.to_string()
    }
}

fuzz_target!(|input: FuzzBook| {
    if input.sheets.is_empty() {
        return;
    }

    // Build materialized owned data so WriteCell slices can borrow cleanly.
    let mut sheet_names: Vec<String> = Vec::new();
    let mut used_names = std::collections::HashSet::new();
    let mut sheet_values: Vec<Vec<(usize, usize, XValue, Option<String>, Option<XStyle>)>> =
        Vec::new();
    let mut sheet_rows: Vec<Vec<XRow>> = Vec::new();

    for (idx, sh) in input.sheets.into_iter().take(4).enumerate() {
        let mut name = sanitize_sheet_name(&sh.name, idx);
        while !used_names.insert(name.to_lowercase()) {
            name = format!("S{idx}_{}", used_names.len());
        }
        sheet_names.push(name);

        // Deduplicate (row, col) and keep coordinates in a compact grid.
        let mut seen_coords = std::collections::HashSet::new();
        let mut cells = Vec::new();
        for c in sh.cells.into_iter().take(32) {
            let row = (c.row as usize) % 32;
            let col = (c.col as usize) % 16;
            if !seen_coords.insert((row, col)) {
                continue;
            }
            let val = match c.value {
                FuzzValue::Number(n) if n.is_finite() => XValue::Number(n),
                FuzzValue::Number(_) => XValue::Empty,
                FuzzValue::Text(s) => {
                    // Keep valid XML 1.0 chars to test real SpreadsheetML round-tripping.
                    let clean: String = s
                        .chars()
                        .filter(|&ch| ch == '\t' || ch == '\n' || ch == '\r' || (ch as u32) >= 0x20)
                        .take(64)
                        .collect();
                    XValue::Text(clean)
                }
                FuzzValue::Bool(b) => XValue::Bool(b),
                FuzzValue::Error(e) => {
                    XValue::Error(EXCEL_ERRORS[(e as usize) % EXCEL_ERRORS.len()].to_string())
                }
                FuzzValue::Empty => XValue::Empty,
            };
            let formula = c.formula.and_then(|f| {
                let clean: String = f
                    .chars()
                    .filter(|&ch| (ch as u32) >= 0x20)
                    .take(48)
                    .collect();
                if clean.is_empty() { None } else { Some(clean) }
            });
            let style = c.style.map(|st| XStyle {
                bold: st.bold,
                color: st.color,
                fill: st.fill,
                num_fmt: st.num_fmt.and_then(|nf| {
                    let clean: String = nf
                        .chars()
                        .filter(|&ch| (ch as u32) >= 0x20)
                        .take(32)
                        .collect();
                    if clean.is_empty() { None } else { Some(clean) }
                }),
                wrap: st.wrap,
            });
            cells.push((row, col, val, formula, style));
        }
        cells.sort_by_key(|(r, c, _, _, _)| (*r, *c));
        sheet_values.push(cells);

        let mut seen_rows = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for r in sh.rows.into_iter().take(16) {
            let row = (r.row as usize) % 32;
            if r.height_pt.is_finite()
                && r.height_pt > 0.5
                && r.height_pt < 409.0
                && seen_rows.insert(row)
            {
                rows.push(XRow {
                    row,
                    height: r.height_pt,
                    custom: true,
                });
            }
        }
        rows.sort_by_key(|r| r.row);
        sheet_rows.push(rows);
    }

    let payload: Vec<(&str, Vec<WriteCell<'_>>, &[XRow])> = sheet_names
        .iter()
        .zip(sheet_values.iter())
        .zip(sheet_rows.iter())
        .map(|((name, cells), rows)| {
            let wc: Vec<WriteCell<'_>> = cells
                .iter()
                .map(|(row, col, val, formula, style)| WriteCell {
                    row: *row,
                    col: *col,
                    value: val,
                    formula: formula.as_deref(),
                    array: None,
                    style: style.as_ref(),
                })
                .collect();
            (name.as_str(), wc, rows.as_slice())
        })
        .collect();

    let bytes = sheets::write_xlsx_book_rows(payload, input.date1904);
    let book = sheets::read_xlsx(&bytes).expect("written xlsx must always read back");
    assert_eq!(book.sheets.len(), sheet_names.len());
    assert_eq!(book.date1904, input.date1904);
    assert!(
        book.not_preserved.is_empty(),
        "written xlsx reported unpreserved features: {:?}",
        book.not_preserved
    );
});
