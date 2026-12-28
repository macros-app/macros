#![no_main]

use libfuzzer_sys::fuzz_target;
use sheets::formula::engine::store_formula;
use sheets::formula::{assist, date, parse, print, refs, textfmt, value};
use sheets::{FormulaEngine, Value, Workbook, WorkbookSource};

fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };

    // 1. Parse arbitrary formula text.
    if let Ok(mut expr) = parse::parse(src) {
        let printed = print::print(&expr);
        let printed_file = print::print_file(&expr);
        let _ = parse::parse(&printed);
        let _ = parse::parse(&printed_file);

        // Exercise reference rewriting operations.
        let mut moved = expr.clone();
        let _ = refs::translate(&mut moved, 1, -1);
        let _ = refs::insert(&mut expr, "Sheet1", refs::Axis::Rows, 0, 2);
        let _ = refs::delete(&mut expr, "Sheet1", refs::Axis::Cols, 0, 1);
    }

    // 2. Editor assist helpers across arbitrary caret offsets.
    let _ = assist::ref_spans(src);
    let mid = src.len() / 2;
    if src.is_char_boundary(mid) {
        let _ = assist::call_context(src, mid);
        let _ = assist::word_before(src, mid);
    }
    let _ = assist::call_context(src, src.len());
    let _ = assist::word_before(src, src.len());

    // 3. Date, time, number, and TEXT format-code parsers.
    let _ = date::parse_datetime(src, Some(2026), false);
    let _ = date::parse_datetime(src, Some(2026), true);
    let _ = date::parse_time(src);
    let _ = value::parse_number(src);
    let _ = value::parse_typed_number(src, Some(2026), false);
    let _ = textfmt::format_value(&Value::Number(1234.567), src, false);
    let _ = textfmt::format_value(&Value::Number(-0.25), src, true);
    let _ = textfmt::format_value(&Value::Text("abc".into()), src, false);

    // 4. Evaluate formula inside a small seeded workbook (catches eval/spill/cycle bugs).
    let trimmed = src.trim();
    if !trimmed.is_empty() && trimmed.len() <= 256 {
        let mut wb = Workbook::from_cells(
            "Sheet1",
            vec![
                (0, 0, "10".into()),
                (0, 1, "20".into()),
                (1, 0, "apple".into()),
                (1, 1, "TRUE".into()),
                (2, 0, "3.5".into()),
                (2, 1, "#N/A".into()),
            ],
        );
        let formula = if trimmed.starts_with('=') {
            trimmed.to_string()
        } else {
            format!("={trimmed}")
        };
        wb.set_cell(0, 0, 2, &store_formula(&formula));
        let mut engine = FormulaEngine::new();
        let source = WorkbookSource::new(&wb, 0);
        engine.rebuild(&source);
        engine.recalc(&source, None);
        let _ = engine.result(0, 2);
    }
});
