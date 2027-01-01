use super::*;

/// What cell `(r, c)` shows under its number format, and whether it aligns
/// right; `None` without one.
fn shown(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> Option<(String, bool)> {
    editor.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        g.formats
            .get(r, c)
            .num
            .and_then(|n| g.number_formatted(r, c, n))
    })
}

const PRICES: &str = "item,price,when\na,1234.5,2024-03-01\nb,0.125,45000\n";

#[gpui::test]
fn number_formats_show_values_without_changing_them(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, PRICES, false);
    let s = |text: &str, right| Some((text.to_string(), right));
    // B2: currency, then a decimal place more and four fewer.
    keys(&ed, cx, "ctrl-n ctrl-f alt-o $");
    assert_eq!(shown(&ed, cx, 1, 1), s("$1,234.50", true));
    assert_eq!(cell(&ed, cx, 1, 1), "1234.5", "the value is untouched");
    keys(&ed, cx, "alt-o .");
    assert_eq!(shown(&ed, cx, 1, 1), s("$1,234.500", true));
    keys(&ed, cx, "alt-o , alt-o , alt-o , alt-o ,");
    assert_eq!(shown(&ed, cx, 1, 1), s("$1,235", true));
    keys(&ed, cx, "alt-o ,");
    assert!(ed.read_with(cx, |e, _| e.status.contains("No fewer decimal places")));
    // Each change is one undo step.
    keys(&ed, cx, "ctrl-/");
    assert_eq!(shown(&ed, cx, 1, 1), s("$1,234.5", true));
    // B3: percent; General steps decimals from what the value shows.
    keys(&ed, cx, "ctrl-n alt-o %");
    assert_eq!(shown(&ed, cx, 2, 1), s("12.50%", true));
    keys(&ed, cx, "alt-o ~");
    assert_eq!(shown(&ed, cx, 2, 1), None);
    keys(&ed, cx, "alt-o .");
    assert_eq!(shown(&ed, cx, 2, 1), s("0.1250", true));
    // C2 holds date text, C3 a date serial: both show as dates.
    keys(&ed, cx, "ctrl-p ctrl-f shift-down alt-o #");
    assert_eq!(shown(&ed, cx, 1, 2), s("2024-03-01", true));
    assert_eq!(shown(&ed, cx, 2, 2), s("2023-03-15", true));
    // Text keeps a number as typed, on the left.
    keys(&ed, cx, "ctrl-g ctrl-p ctrl-b alt-o @");
    assert_eq!(shown(&ed, cx, 1, 1), s("1234.5", false));
    // Any format code, from the prompt or from Scheme.
    keys(&ed, cx, "alt-o n");
    submit(&ed, cx, "#,##0.0 \"kg\"");
    assert_eq!(shown(&ed, cx, 1, 1), s("1,234.5 kg", true));
    keys(&ed, cx, "alt-o n");
    submit(&ed, cx, "currency");
    assert_eq!(shown(&ed, cx, 1, 1), s("$1,234.50", true));
    scheme(
        &ed,
        cx,
        "(grid-set-cell-number-format 2 \"C\" \"d mmm yyyy\")",
    );
    assert_eq!(shown(&ed, cx, 2, 2), s("15 Mar 2023", true));
    scheme(&ed, cx, "(grid-set-cell-number-format 2 \"C\" 'general)");
    assert_eq!(shown(&ed, cx, 2, 2), None);
    // Clearing formatting clears the number format too.
    keys(&ed, cx, "alt-o d");
    assert!(fmt(&ed, cx, 1, 1).is_plain());
}

#[gpui::test]
fn formatted_csv_saves_as_xlsx_and_reopens_formatted(cx: &mut TestAppContext) {
    use sheets::grid::cellfmt::{NumCode, color_index};
    let (ed, path) = setup(cx, PRICES, true);
    // Evil: `f` is the format prefix. B2 currency + bold; an empty E2 filled.
    keys(&ed, cx, "j l f $ f b l l l f f");
    assert!(fmt(&ed, cx, 1, 1).bold);
    assert_eq!(fmt(&ed, cx, 1, 4).fill, color_index("red"));
    // Saving offers Save As .xlsx, naming why.
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::SaveBuffer, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let mb = e.minibuffer.as_ref().expect("a save-as prompt");
        assert!(matches!(mb.purpose, MinibufferPurpose::GridSaveAsXlsx));
        assert!(mb.prompt.contains("formatting"), "{}", mb.prompt);
    });
    ed.update(cx, |e, _| e.minibuffer = None);
    let ok = ed.update(cx, |e, cx| e.save_all_modified(true, cx));
    assert!(!ok, "quit-time save refuses a formatted CSV");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), PRICES);
    // The .xlsx keeps the formatting and opens with it again, unprotected.
    let xlsx = path.with_extension("xlsx");
    ed.update(cx, |e, cx| e.grid_save_as_xlsx(&xlsx.to_string_lossy(), cx));
    settle(&ed, cx);
    let l =
        super::grid::xlsx::load(&std::fs::read(&xlsx).unwrap(), 0, &Default::default()).unwrap();
    assert!(l.lossy.is_empty(), "{:?}", l.lossy);
    let mut formats = l.formats.clone();
    formats.sort_by_key(|(at, _)| *at);
    assert_eq!(
        formats,
        [
            (
                (1, 1),
                sheets::grid::cellfmt::CellFmt {
                    bold: true,
                    num: NumCode::intern("$#,##0.00"),
                    ..Default::default()
                }
            ),
            (
                (1, 4),
                sheets::grid::cellfmt::CellFmt {
                    fill: color_index("red"),
                    ..Default::default()
                }
            ),
        ]
    );
    assert_eq!(l.wb.cell(SHEET, 1, 1), "1234.5");
    // Saving the .xlsx in place keeps it too.
    keys(&ed, cx, "f %");
    save(&ed, cx);
    let l =
        super::grid::xlsx::load(&std::fs::read(&xlsx).unwrap(), 0, &Default::default()).unwrap();
    let e2 = l.formats.iter().find(|(at, _)| *at == (1, 4)).unwrap().1;
    assert_eq!(e2.num, NumCode::intern("0.00%"));
}

#[gpui::test]
fn helix_grid_format_keys(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, PRICES, true);
    ed.update(cx, |e, cx| e.run_script_blocking("(helix-mode)", cx));
    settle(&ed, cx);
    assert!(ed.read_with(cx, |e, _| e.modal_helix));
    keys(&ed, cx, "j l f %");
    assert_eq!(shown(&ed, cx, 1, 1), Some(("123450.00%".to_string(), true)));
    keys(&ed, cx, "f ,");
    assert_eq!(shown(&ed, cx, 1, 1), Some(("123450.0%".to_string(), true)));
    keys(&ed, cx, "f ~");
    assert_eq!(shown(&ed, cx, 1, 1), None);
}

// --- Range fill (Excel's Ctrl+D / Ctrl+R / Ctrl+Enter) ---------------------

const FILL: &str = "item,price,qty,total\na,2,3,\nb,4,5,\nc,6,7,\nd,8,9,\n";

fn hist_len(editor: &Entity<Editor>, cx: &mut TestAppContext) -> usize {
    editor.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().hist_len())
}

#[gpui::test]
fn fill_down_copies_values_formulas_and_formats_as_one_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, FILL, false);
    // Values copy as they are: no series (that's S-RET).
    scheme(&ed, cx, "(grid-select-range 1 1 4 1)");
    keys(&ed, cx, "ctrl-c d");
    for r in 1..=4 {
        assert_eq!(cell(&ed, cx, r, 1), "2", "B{}", r + 1);
    }
    keys(&ed, cx, "ctrl-/");
    assert_eq!(cell(&ed, cx, 4, 1), "8", "undone");
    // A formula moves its relative references; `$` ones stay.
    scheme(&ed, cx, "(grid-set-cell 1 3 \"=B2*C2+$B$2\")");
    scheme(&ed, cx, "(grid-set-cell-bold 1 3 #t)");
    scheme(&ed, cx, "(grid-set-cell-number-format 1 3 'currency)");
    let before = hist_len(&ed, cx);
    scheme(&ed, cx, "(grid-select-range 1 3 4 3)");
    keys(&ed, cx, "ctrl-c d");
    assert_eq!(source(&ed, cx, 2, 3), "=B3*C3+$B$2");
    assert_eq!(source(&ed, cx, 4, 3), "=B5*C5+$B$2");
    assert_eq!(
        source(&ed, cx, 1, 3),
        "=B2*C2+$B$2",
        "the first row is the source"
    );
    assert_eq!(cell(&ed, cx, 4, 3), "74", "8*9+2");
    assert!(fmt(&ed, cx, 3, 3).bold, "formatting is copied too");
    assert!(fmt(&ed, cx, 4, 3).num.is_some());
    assert_eq!(
        fmt(&ed, cx, 4, 3).num,
        fmt(&ed, cx, 1, 3).num,
        "the number format"
    );
    assert_eq!(hist_len(&ed, cx), before + 1, "one undo step");
    keys(&ed, cx, "ctrl-/");
    assert_eq!(source(&ed, cx, 2, 3), "");
    assert_eq!(source(&ed, cx, 4, 3), "");
    assert!(!fmt(&ed, cx, 3, 3).bold, "the formats undo with the values");
    assert!(fmt(&ed, cx, 1, 3).bold, "the source keeps its own");
}

#[gpui::test]
fn fill_right_and_fill_without_a_selection(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, FILL, true);
    // Fill right from the first column of D2:F2.
    scheme(&ed, cx, "(grid-set-cell 1 3 \"=B2*$C2\")");
    scheme(&ed, cx, "(grid-select-range 1 3 1 5)");
    keys(&ed, cx, "alt-r");
    assert_eq!(source(&ed, cx, 1, 4), "=C2*$C2");
    assert_eq!(source(&ed, cx, 1, 5), "=D2*$C2");
    // No selection: M-d copies from the cell above, M-r from the left.
    scheme(&ed, cx, "(grid-move-to 2 1)");
    keys(&ed, cx, "alt-d");
    assert_eq!(cell(&ed, cx, 2, 1), "2", "B3 from B2");
    scheme(&ed, cx, "(grid-move-to 3 2)");
    keys(&ed, cx, "alt-r");
    assert_eq!(cell(&ed, cx, 3, 2), "6", "C4 from B4");
    // The first data row has only the header above it: nothing to fill.
    scheme(&ed, cx, "(grid-move-to 1 0)");
    keys(&ed, cx, "alt-d");
    assert_eq!(cell(&ed, cx, 1, 0), "a", "the header isn't copied");
    // One selected row fills from the row above (Excel's Ctrl+D).
    scheme(&ed, cx, "(grid-select-range 4 0 4 1)");
    keys(&ed, cx, "alt-d");
    assert_eq!(
        (cell(&ed, cx, 4, 0), cell(&ed, cx, 4, 1)),
        ("c".into(), "6".into())
    );
}

#[gpui::test]
fn fill_down_skips_filtered_rows(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, FILL, false);
    scheme(&ed, cx, "(grid-set-cell 1 3 \"=B2*C2\")");
    // Hide row 4 (qty 7).
    scheme(&ed, cx, "(grid-filter-rows \"C\" \"!=\" \"7\")");
    scheme(&ed, cx, "(grid-select-range 1 3 4 3)");
    keys(&ed, cx, "ctrl-c d");
    assert_eq!(source(&ed, cx, 2, 3), "=B3*C3");
    assert_eq!(source(&ed, cx, 3, 3), "", "the hidden row is left alone");
    assert_eq!(source(&ed, cx, 4, 3), "=B5*C5");
    // The fill-selection commit skips it too.
    scheme(&ed, cx, "(grid-select-range 1 0 4 0)");
    keys(&ed, cx, "z ctrl-enter");
    assert_eq!(cell(&ed, cx, 2, 0), "z");
    assert_eq!(cell(&ed, cx, 3, 0), "c", "hidden");
    assert_eq!(cell(&ed, cx, 4, 0), "z");
}

#[gpui::test]
fn ctrl_enter_writes_the_entry_into_every_selected_cell(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, FILL, false);
    // Select B2:C3 with the cursor ending on C3, type a formula, C-RET.
    keys(&ed, cx, "down right shift-down shift-right");
    assert_eq!(cursor(&ed, cx), (2, 2));
    let before = hist_len(&ed, cx);
    keys(&ed, cx, "= b 2 + $ b $ 2 ctrl-enter");
    assert_eq!(source(&ed, cx, 2, 2), "=B2+$B$2", "the cell typed in");
    assert_eq!(source(&ed, cx, 1, 1), "=A1+$B$2");
    assert_eq!(source(&ed, cx, 1, 2), "=B1+$B$2");
    assert_eq!(source(&ed, cx, 2, 1), "=A2+$B$2");
    assert_eq!(hist_len(&ed, cx), before + 1, "one undo step");
    assert_eq!(cursor(&ed, cx), (2, 2), "the cursor stays");
    assert_eq!(
        eval(&ed, cx, "(grid-selection)"),
        "(1 1 2 2)",
        "so does the selection"
    );
    // A plain value, over the same selection.
    keys(&ed, cx, "7 ctrl-enter");
    for (r, c) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        assert_eq!(cell(&ed, cx, r, c), "7");
    }
    keys(&ed, cx, "ctrl-/");
    assert_eq!(source(&ed, cx, 1, 1), "=A1+$B$2", "undo is one step");
    keys(&ed, cx, "ctrl-/");
    assert_eq!(
        (cell(&ed, cx, 1, 1), cell(&ed, cx, 2, 2)),
        ("2".into(), "5".into())
    );
    // Outside the editor, C-RET fills the selection with the cursor cell.
    scheme(&ed, cx, "(grid-select-range 1 1 2 2)");
    keys(&ed, cx, "ctrl-enter");
    assert_eq!(
        (cell(&ed, cx, 1, 1), cell(&ed, cx, 1, 2)),
        ("5".into(), "5".into())
    );
    // On one cell C-RET is still a line break, and RET commits.
    keys(&ed, cx, "ctrl-g down x ctrl-enter y enter");
    assert_eq!(cell(&ed, cx, 3, 2), "x\ny");
}

#[gpui::test]
fn evil_fill_selection_after_visual_change(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, FILL, true);
    keys(&ed, cx, "j l v j c 9 ctrl-enter");
    assert_eq!(
        (cell(&ed, cx, 1, 1), cell(&ed, cx, 2, 1)),
        ("9".into(), "9".into())
    );
    assert_eq!(cell(&ed, cx, 3, 1), "6");
    keys(&ed, cx, "u");
    assert_eq!(
        (cell(&ed, cx, 1, 1), cell(&ed, cx, 2, 1)),
        ("2".into(), "4".into())
    );
}

/// Wrap Text: `M-o w` (`f w` under evil) and `grid-set-cell-wrap`, one undo
/// step each; the flag and the row's automatic height move with a sort; an
/// `.xlsx` keeps the flag and heights set by hand, and opens unprotected.
#[gpui::test]
fn wrap_text_toggles_follows_sorts_and_saves_to_xlsx(cx: &mut TestAppContext) {
    use sheets::grid::view::DEFAULT_ROW_HEIGHT;
    let (ed, path) = setup(cx, NUMS, false);
    keys(&ed, cx, "ctrl-n ctrl-f alt-o w");
    assert!(fmt(&ed, cx, 1, 1).wrap);
    assert!(ed.read_with(cx, |e, _| e.status.contains("Wrap text")));
    keys(&ed, cx, "ctrl-/");
    assert!(!fmt(&ed, cx, 1, 1).wrap);
    keys(&ed, cx, "ctrl-shift-/");
    assert!(fmt(&ed, cx, 1, 1).wrap);
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell 1 0 \"one two three four five six\")
                (grid-set-cell-wrap 1 0 #t))",
    );
    assert!(fmt(&ed, cx, 1, 0).wrap);
    let m = sheets::grid::wrap::Metrics {
        char_px: 8.0,
        line_px: 18.0,
        pad_px: 3.0,
    };
    let fit = |cx: &mut TestAppContext| {
        ed.update(cx, |e, _| {
            let g = e.active.grid.as_deref_mut().unwrap();
            g.view.cols.set(0, 64.0);
            g.fit_wrapped_rows(0..6, m);
        })
    };
    let height = |cx: &mut TestAppContext, r| {
        ed.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().view.rows.size(r))
    };
    fit(cx);
    // "one two" / "three" / "four" / "five" / "six".
    let tall = DEFAULT_ROW_HEIGHT + 4.0 * 18.0;
    assert_eq!(height(cx, 1), tall);
    // Sorting n descending takes row 2 (n = 1) to the bottom, wrap and
    // height and all; undo brings them back.
    keys(&ed, cx, "ctrl-c ctrl-r");
    assert_eq!(cell(&ed, cx, 4, 0), "one two three four five six");
    assert!(fmt(&ed, cx, 4, 0).wrap && fmt(&ed, cx, 4, 1).wrap);
    assert!(!fmt(&ed, cx, 1, 0).wrap);
    assert_eq!(height(cx, 4), tall);
    assert_eq!(height(cx, 1), DEFAULT_ROW_HEIGHT);
    keys(&ed, cx, "ctrl-/");
    assert!(fmt(&ed, cx, 1, 0).wrap && !fmt(&ed, cx, 4, 0).wrap);
    fit(cx);
    assert_eq!(height(cx, 1), tall);
    // A height set by hand wins, and saves.
    scheme(&ed, cx, "(grid-set-row-height 2 45)");
    let xlsx = path.with_extension("xlsx");
    ed.update(cx, |e, cx| e.grid_save_as_xlsx(&xlsx.to_string_lossy(), cx));
    settle(&ed, cx);
    let l =
        super::grid::xlsx::load(&std::fs::read(&xlsx).unwrap(), 0, &Default::default()).unwrap();
    assert!(l.lossy.is_empty(), "{:?}", l.lossy);
    let wrapped: Vec<_> = l
        .formats
        .iter()
        .filter(|(_, f)| f.wrap)
        .map(|(at, _)| *at)
        .collect();
    assert_eq!(wrapped.len(), 2);
    assert!(wrapped.contains(&(1, 0)) && wrapped.contains(&(1, 1)));
    assert_eq!(l.rows, [(2, 45.0)], "only heights set by hand read back");
    assert_eq!(l.wb.cell(SHEET, 1, 0), "one two three four five six");
}

#[gpui::test]
fn evil_wrap_text_key(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, true);
    keys(&ed, cx, "j f w");
    assert!(fmt(&ed, cx, 1, 0).wrap);
    keys(&ed, cx, "f d");
    assert!(fmt(&ed, cx, 1, 0).is_plain());
}
