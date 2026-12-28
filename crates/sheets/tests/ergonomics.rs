//! Public API ergonomics & integration tests for the `sheets` crate.

use std::collections::HashMap;

use sheets::prelude::*;

#[test]
fn csv_to_formula_engine_via_workbook_source() {
    let mut wb = open_csv(b"item,qty,price\napple,3,1.50\npear,4,2.25\n");
    assert_eq!(wb.used_rows(0), 3);
    assert_eq!(wb.used_cols(0), 3);

    wb.set_cell(0, 1, 3, &store_formula("=B2*C2"));
    wb.set_cell(0, 2, 3, &store_formula("=B3*C3"));
    wb.set_cell(0, 3, 3, &store_formula("=SUM(D2:D3)"));

    let mut engine = FormulaEngine::new();
    let src = WorkbookSource::new(&wb, 0);
    engine.rebuild(&src);
    engine.recalc(&src, None);

    assert_eq!(engine.result(1, 3), Some(&Value::Number(4.5)));
    assert_eq!(engine.result(2, 3), Some(&Value::Number(9.0)));
    assert_eq!(engine.result(3, 3), Some(&Value::Number(13.5)));
}

#[test]
fn cross_sheet_workbook_source_evaluates_sibling_sheet_refs() {
    let mut wb = open_csv_with_hint(b"rate\n0.1\n", Some("csv"));
    wb.set_cell(0, 1, 1, &store_formula("=Costs!A1*A2"));

    let mut others = HashMap::new();
    others.insert(
        "costs".to_string(),
        SheetValues::from_cells([(0, 0, Value::Number(250.0))]),
    );

    let mut engine = FormulaEngine::new();
    let src = WorkbookSource::with_other_sheets(&wb, 0, &others);
    engine.rebuild(&src);
    engine.recalc(&src, None);

    assert_eq!(engine.result(1, 1), Some(&Value::Number(25.0)));
}

#[test]
fn xlsx_multi_sheet_round_trip_via_top_level_helpers() {
    let total_val = XValue::Number(42.0);
    let label_val = XValue::Text("Answer".into());
    let bold = XStyle {
        bold: true,
        ..XStyle::default()
    };

    let bytes = write_xlsx_book(
        vec![
            (
                "Summary",
                vec![
                    WriteCell {
                        row: 0,
                        col: 0,
                        value: &label_val,
                        formula: None,
                        array: None,
                        style: Some(&bold),
                    },
                    WriteCell {
                        row: 0,
                        col: 1,
                        value: &total_val,
                        formula: Some("6*7"),
                        array: None,
                        style: None,
                    },
                ],
            ),
            (
                "Notes",
                vec![WriteCell {
                    row: 0,
                    col: 0,
                    value: &label_val,
                    formula: None,
                    array: None,
                    style: None,
                }],
            ),
        ],
        false,
    );

    let book = read_xlsx(&bytes).expect("valid xlsx");
    assert!(book.not_preserved.is_empty());
    assert_eq!(book.sheets.len(), 2);
    assert_eq!(book.sheets[0].name, "Summary");
    assert_eq!(book.sheets[1].name, "Notes");
    assert_eq!(book.sheets[0].cells[1].value, XValue::Number(42.0));
    assert_eq!(
        book.sheets[0].cells[1].formula,
        Some(XFormula::Normal("6*7".into()))
    );
}

#[test]
fn a1_and_sidecar_helpers_are_ergonomic() {
    assert_eq!(col_name(0), "A");
    assert_eq!(cell_name(6, 2), "C7");
    assert_eq!(parse_ref("$C$7"), Some((6, 2)));
    assert_eq!(parse_col_name("AA"), Some(26));

    let dir = std::env::temp_dir().join(format!("sheets-ergonomics-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let csv_path = dir.join("budget.csv");
    let sc = Sidecar {
        cols: vec![(0, 140.0), (1, 90.0)],
        zoom: Some(1.1),
        header: Some(true),
        freeze: Some(1),
        ..Sidecar::default()
    };
    sc.store_in(&dir, &csv_path);
    assert_eq!(Sidecar::load_in(&dir, &csv_path), Some(sc));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tall_sparse_broadcast_formula_evaluates_quickly_and_accurately() {
    let mut wb = Workbook::from_cells(
        "Sheet1",
        vec![
            (0, 0, "10".into()),
            (0, 1, "20".into()),
            (1, 0, "apple".into()),
            (1, 1, "TRUE".into()),
        ],
    );
    // Regression for fuzzer-found pathological broadcast chains over tall sparse ranges.
    wb.set_cell(
        0,
        0,
        2,
        &store_formula("=COUNTA(2:50000&\"x\"&100:50000<8<88)"),
    );
    let mut engine = FormulaEngine::new();
    let src = WorkbookSource::new(&wb, 0);
    engine.rebuild(&src);
    engine.recalc(&src, None);
    // Every cell in the 49,999 x 3 broadcast evaluates to a boolean or #N/A, all non-empty.
    assert_eq!(
        engine.result(0, 2),
        Some(&Value::Number((49_999 * 3) as f64))
    );
}
