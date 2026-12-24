use super::*;

// ---- find & replace ----------------------------------------------------------

const CITIES: &str = "name,city,code\nann,Paris,a1\nbob,paris,b2\ncat,Rome,c3\ndan,PARIS,d4\n";

/// Type `input` into the open minibuffer and submit it.
fn minibuffer(editor: &Entity<Editor>, cx: &mut TestAppContext, input: &str) {
    editor.update(cx, |e, cx| {
        e.type_text(None, input, cx);
        e.mb_submit(cx);
    });
    settle(editor, cx);
}

fn column(editor: &Entity<Editor>, cx: &mut TestAppContext, c: usize) -> Vec<String> {
    (0..5).map(|r| cell(editor, cx, r, c)).collect()
}

#[gpui::test]
fn replace_all_literal_copies_case_and_undoes_in_one_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CITIES, false);
    keys(&ed, cx, "alt-%");
    assert!(
        ed.read_with(cx, |e, _| e.minibuffer.is_some()),
        "M-% prompts in a grid"
    );
    minibuffer(&ed, cx, "paris");
    minibuffer(&ed, cx, "lyon");
    // `!` at the first cell: every remaining one, the whole sheet (nothing
    // is selected), case copied from each match.
    keys(&ed, cx, "!");
    assert_eq!(column(&ed, cx, 1), ["city", "Lyon", "lyon", "Rome", "LYON"]);
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("Replaced 3 cells"), "{}", e.status);
        assert!(e.read_key_pending.is_none(), "the session ended");
    });
    keys(&ed, cx, "ctrl-/");
    assert_eq!(
        column(&ed, cx, 1),
        ["city", "Paris", "paris", "Rome", "PARIS"]
    );
}

#[gpui::test]
fn query_replace_asks_per_cell_and_the_session_is_one_undo_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CITIES, true);
    // An earlier edit, its own undo step.
    scheme(&ed, cx, "(grid-set-cell 3 0 \"CAT\")");
    scheme(&ed, cx, "(grid-query-replace)");
    minibuffer(&ed, cx, "paris");
    minibuffer(&ed, cx, "lyon");
    assert_eq!(cursor(&ed, cx), (1, 1), "the first matching cell");
    keys(&ed, cx, "y");
    assert_eq!(cell(&ed, cx, 1, 1), "Lyon", "replaced as you go");
    assert_eq!(cursor(&ed, cx), (2, 1));
    keys(&ed, cx, "n y");
    assert_eq!(
        column(&ed, cx, 1),
        ["city", "Lyon", "paris", "Rome", "LYON"]
    );
    ed.read_with(cx, |e, _| {
        assert!(e.read_key_pending.is_none(), "past the last cell: done");
        assert!(e.status.contains("Replaced 2 cells"), "{}", e.status);
    });
    keys(&ed, cx, "u");
    assert_eq!(
        column(&ed, cx, 1),
        ["city", "Paris", "paris", "Rome", "PARIS"]
    );
    assert_eq!(cell(&ed, cx, 3, 0), "CAT", "one u undid only the session");
    keys(&ed, cx, "u");
    assert_eq!(cell(&ed, cx, 3, 0), "cat");
    // `q` stops early, keeping what was replaced; an empty FROM reuses the
    // last pair.
    scheme(&ed, cx, "(grid-query-replace)");
    minibuffer(&ed, cx, "");
    keys(&ed, cx, "y q");
    assert_eq!(
        column(&ed, cx, 1),
        ["city", "Lyon", "paris", "Rome", "PARIS"]
    );
    ed.read_with(cx, |e, _| assert!(e.read_key_pending.is_none()));
}

#[gpui::test]
fn replace_regexp_expands_capture_groups(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CITIES, true);
    scheme(&ed, cx, "(grid-replace-regexp)");
    minibuffer(&ed, cx, r"^([a-z])(\d)$");
    minibuffer(&ed, cx, r"\2-\1 (\&)");
    assert_eq!(
        column(&ed, cx, 2),
        ["code", "1-a (a1)", "2-b (b2)", "3-c (c3)", "4-d (d4)"]
    );
    // A bad regexp changes nothing and says why.
    scheme(&ed, cx, "(grid-replace-all \"(\" \"x\" 'regexp 'sheet)");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("Invalid regexp"), "{}", e.status)
    });
    assert_eq!(cell(&ed, cx, 1, 2), "1-a (a1)");
    keys(&ed, cx, "u");
    assert_eq!(column(&ed, cx, 2), ["code", "a1", "b2", "c3", "d4"]);
}

#[gpui::test]
fn replace_stays_inside_the_selection(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CITIES, true);
    // B2:C3 selected: the cities and codes of ann and bob only.
    scheme(&ed, cx, "(grid-select-range 1 1 2 2)");
    scheme(&ed, cx, "(grid-replace-all \"a\" \"_\" 'literal 'auto)");
    assert_eq!(cell(&ed, cx, 1, 1), "P_ris");
    assert_eq!(cell(&ed, cx, 1, 2), "_1");
    assert_eq!(cell(&ed, cx, 2, 1), "p_ris");
    assert_eq!(cell(&ed, cx, 1, 0), "ann", "column A is outside");
    assert_eq!(cell(&ed, cx, 4, 1), "PARIS", "row 5 is outside");
    // `:s` works on the selection too, `:%s` on the whole sheet.
    let ex = |ed: &Entity<Editor>, cx: &mut TestAppContext, line: &str| {
        ed.update(cx, |e, cx| e.run_ex_command(line, cx));
        settle(ed, cx);
    };
    scheme(&ed, cx, "(grid-select-range 3 0 4 0)");
    ex(&ed, cx, r"s/(\w)$/[\1]/");
    assert_eq!(cell(&ed, cx, 3, 0), "ca[t]");
    assert_eq!(cell(&ed, cx, 4, 0), "da[n]");
    assert_eq!(cell(&ed, cx, 1, 0), "ann");
    ex(&ed, cx, "%s/n/N/g");
    assert_eq!(cell(&ed, cx, 0, 0), "Name");
    assert_eq!(cell(&ed, cx, 1, 0), "aNN", "g: every match in the cell");
    ex(&ed, cx, "%s/r/R/");
    assert_eq!(
        cell(&ed, cx, 2, 1),
        "p_Ris",
        "no g: the first match per cell"
    );
    assert_eq!(cell(&ed, cx, 3, 1), "Rome", "no i: case-sensitive");
    // `c` asks, like M-%.
    ex(&ed, cx, "%s/ome/OME/c");
    ed.read_with(cx, |e, _| assert!(e.read_key_pending.is_some()));
    keys(&ed, cx, "y");
    assert_eq!(cell(&ed, cx, 3, 1), "ROME");
    // A line range is refused.
    ex(&ed, cx, "1,2s/a/b/");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("no line range"), "{}", e.status)
    });
}

#[gpui::test]
fn replace_skips_rows_a_filter_hides(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CITIES, true);
    scheme(
        &ed,
        cx,
        "(grid-filter-rows \"B\" \"matches\" \"(?i)paris\")",
    );
    assert_eq!(eval(&ed, cx, "(grid-row-visible? 3)"), "#false");
    scheme(&ed, cx, "(grid-replace-all \"a\" \"4\" 'literal 'sheet)");
    assert_eq!(cell(&ed, cx, 1, 0), "4nn");
    assert_eq!(cell(&ed, cx, 4, 0), "d4n");
    assert_eq!(cell(&ed, cx, 3, 0), "cat", "the hidden row is untouched");
    assert_eq!(cell(&ed, cx, 3, 1), "Rome");
    keys(&ed, cx, "u");
    assert_eq!(cell(&ed, cx, 1, 0), "ann");
    assert_eq!(cell(&ed, cx, 4, 0), "dan");
}

#[gpui::test]
fn replace_matches_a_formula_by_its_text(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "x,y\n3,\n4,\n", true);
    scheme(&ed, cx, "(grid-set-cell 1 1 \"=A2*2\")");
    assert_eq!(cell(&ed, cx, 1, 1), "6");
    scheme(&ed, cx, "(grid-replace-all \"A2\" \"A3\" 'literal 'sheet)");
    assert_eq!(source(&ed, cx, 1, 1), "=A3*2");
    assert_eq!(cell(&ed, cx, 1, 1), "8", "the formula recalculated");
    // The displayed value is not what's matched.
    scheme(&ed, cx, "(grid-replace-all \"8\" \"9\" 'literal 'sheet)");
    assert_eq!(source(&ed, cx, 1, 1), "=A3*2");
}

// ---- paste special ----------------------------------------------------------

fn is_formula_cell(editor: &Entity<Editor>, cx: &mut TestAppContext, r: usize, c: usize) -> bool {
    editor.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().is_formula_at(r, c)
    })
}

/// A sheet whose C2:C5 are formulas: a sum, an error, a sum that isn't
/// exact in binary, and text that starts with `=`.
fn formula_sheet(cx: &mut TestAppContext, evil: bool) -> (Entity<Editor>, TempFile) {
    let (ed, path) = setup(cx, "a,b,c\n1,2,\n3,0,\n0.1,0.2,\nx,y,\n", evil);
    scheme(
        &ed,
        cx,
        r#"(grid-set-cells (list (list 1 2 "=A2+B2") (list 2 2 "=A3/B3")
                                 (list 3 2 "=A4+B4") (list 4 2 "=\"=\"&A5")))"#,
    );
    assert_eq!(
        (
            cell(&ed, cx, 1, 2),
            cell(&ed, cx, 2, 2),
            cell(&ed, cx, 3, 2)
        ),
        ("3".into(), "#DIV/0!".into(), "0.3".into())
    );
    (ed, path)
}

#[gpui::test]
fn paste_values_pastes_results_exactly_as_one_undo_step(cx: &mut TestAppContext) {
    let (ed, _) = formula_sheet(cx, false);
    // Copy C2:C5, paste values at D2.
    ed.update(cx, |e, cx| e.grid_goto_address("C2", cx));
    keys(&ed, cx, "shift-down shift-down shift-down alt-w");
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "ctrl-c ctrl-y");
    for r in 1..=4 {
        assert!(!is_formula_cell(&ed, cx, r, 3), "D{} is a value", r + 1);
    }
    assert_eq!(source(&ed, cx, 1, 3), "3");
    assert_eq!(
        source(&ed, cx, 2, 3),
        "#DIV/0!",
        "an error pastes as itself"
    );
    assert_eq!(
        source(&ed, cx, 3, 3),
        "0.30000000000000004",
        "the exact result, not the 15 digits shown"
    );
    assert_eq!(cell(&ed, cx, 4, 3), "=x", "`=` text stays text");
    assert_eq!(source(&ed, cx, 4, 3), "'=x");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("values"), "{}", e.status)
    });
    // The pasted values read back as what they were.
    scheme(
        &ed,
        cx,
        r#"(grid-set-cells (list (list 1 4 "=ISERROR(D3)") (list 2 4 "=D4=A4+B4")))"#,
    );
    assert_eq!(cell(&ed, cx, 1, 4), "TRUE", "the pasted error is an error");
    assert_eq!(cell(&ed, cx, 2, 4), "TRUE", "the pasted number is exact");
    // The source is untouched; one undo removes the E formulas, one more the
    // whole paste.
    assert!(is_formula_cell(&ed, cx, 1, 2));
    keys(&ed, cx, "ctrl-/ ctrl-/");
    for r in 1..=4 {
        assert_eq!(cell(&ed, cx, r, 3), "", "D{} back to empty", r + 1);
    }
    // A plain paste of the same copy still pastes formulas.
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "ctrl-y");
    assert_eq!(source(&ed, cx, 1, 3), "=B2+C2");
}

#[gpui::test]
fn paste_values_with_the_kill_ring_and_outside_text(cx: &mut TestAppContext) {
    let (ed, _) = formula_sheet(cx, false);
    ed.update(cx, |e, cx| e.grid_goto_address("C2", cx));
    keys(&ed, cx, "shift-down alt-w");
    // Outside text joins the kill ring; as values, `=…` stays text.
    clipboard(&ed, cx, "=1+1");
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "ctrl-c ctrl-y");
    assert_eq!(cell(&ed, cx, 1, 3), "=1+1");
    assert!(!is_formula_cell(&ed, cx, 1, 3));
    // M-y swaps in the grid copy, still as values.
    keys(&ed, cx, "alt-y");
    assert_eq!(
        (source(&ed, cx, 1, 3), source(&ed, cx, 2, 3)),
        ("3".into(), "#DIV/0!".into())
    );
    assert!(!is_formula_cell(&ed, cx, 1, 3));
    // One undo removes the yank-popped paste.
    keys(&ed, cx, "ctrl-/");
    assert_eq!(
        (cell(&ed, cx, 1, 3), cell(&ed, cx, 2, 3)),
        ("".into(), "".into())
    );
}

#[gpui::test]
fn paste_values_across_sheets(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, NUMS, false);
    let book = path.with_file_name("multi.xlsx");
    std::fs::write(
        &book,
        include_bytes!("../../../crates/sheets/src/xlsx/testdata/pkg/multi.xlsx").as_slice(),
    )
    .unwrap();
    let b = book.clone();
    ed.update(cx, |e, cx| {
        e.open_grid(
            "multi.xlsx".into(),
            b.clone(),
            std::fs::read(&b).unwrap(),
            cx,
        );
    });
    settle(&ed, cx);
    // First!B1 reads Second; copy it and paste its value onto Third.
    scheme(&ed, cx, r#"(grid-set-cell 0 1 "=Second!A1&\"!\"")"#);
    assert_eq!(cell(&ed, cx, 0, 1), "two!");
    ed.update(cx, |e, cx| e.grid_goto_address("B1", cx));
    keys(&ed, cx, "alt-w");
    scheme(&ed, cx, "(grid-open-sheet \"Third\")");
    ed.update(cx, |e, cx| e.grid_goto_address("C3", cx));
    keys(&ed, cx, "ctrl-c ctrl-y");
    assert_eq!(source(&ed, cx, 2, 2), "two!");
    assert!(!is_formula_cell(&ed, cx, 2, 2));
    // Changing Second doesn't reach the pasted value.
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    scheme(&ed, cx, "(grid-set-cell 0 0 \"deux\")");
    scheme(&ed, cx, "(grid-open-sheet \"Third\")");
    assert_eq!(cell(&ed, cx, 2, 2), "two!");
}

#[gpui::test]
fn formulas_to_values_in_place(cx: &mut TestAppContext) {
    let (ed, _) = formula_sheet(cx, true);
    // Select A2:C4 (values and formulas): only the formulas change.
    ed.update(cx, |e, cx| e.grid_goto_address("A2", cx));
    keys(&ed, cx, "v j j l l z v");
    assert_eq!(source(&ed, cx, 1, 2), "3");
    assert_eq!(source(&ed, cx, 2, 2), "#DIV/0!");
    assert_eq!(source(&ed, cx, 3, 2), "0.30000000000000004");
    assert_eq!(source(&ed, cx, 1, 0), "1", "values untouched");
    assert!(
        is_formula_cell(&ed, cx, 4, 2),
        "C5 was outside the selection"
    );
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("Converted 3 formulas"), "{}", e.status)
    });
    // Frozen: the inputs no longer reach them.
    scheme(&ed, cx, "(grid-set-cell 1 0 \"100\")");
    assert_eq!(cell(&ed, cx, 1, 2), "3");
    // One undo for the edit, one for the conversion.
    keys(&ed, cx, "escape u u");
    for r in 1..=3 {
        assert!(is_formula_cell(&ed, cx, r, 2), "C{} a formula again", r + 1);
    }
    assert_eq!(cell(&ed, cx, 1, 2), "3");
    // Nothing to convert.
    ed.update(cx, |e, cx| e.grid_goto_address("A2", cx));
    keys(&ed, cx, "z v");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("No formulas"), "{}", e.status)
    });
}

#[gpui::test]
fn paste_special_picks_formats_and_transpose(cx: &mut TestAppContext) {
    let (ed, _) = formula_sheet(cx, true);
    // Bold A2, copy A2:B3, paste only its formats at D2 (picked by name).
    scheme(&ed, cx, "(grid-set-cell-bold 1 0 #t)");
    ed.update(cx, |e, cx| e.grid_goto_address("A2", cx));
    keys(&ed, cx, "v j l y");
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "z shift-p");
    submit(&ed, cx, "formats");
    let bold = |ed: &Entity<Editor>, cx: &mut TestAppContext, r, c| {
        ed.read_with(cx, |e, _| {
            e.active.grid.as_ref().unwrap().formats.get(r, c).bold
        })
    };
    assert!(bold(&ed, cx, 1, 3));
    assert!(!bold(&ed, cx, 1, 4));
    assert_eq!(cell(&ed, cx, 1, 3), "", "formats only");
    keys(&ed, cx, "u");
    assert!(!bold(&ed, cx, 1, 3), "one undo");
    // Transposed: A2:B3 lands as D2:E3 with rows as columns.
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "z shift-p");
    submit(&ed, cx, "transpose");
    assert_eq!(
        (
            cell(&ed, cx, 1, 3),
            cell(&ed, cx, 1, 4),
            cell(&ed, cx, 2, 3),
            cell(&ed, cx, 2, 4)
        ),
        ("1".into(), "3".into(), "2".into(), "0".into())
    );
    // And transposed formulas move with their cells: C2:C3 → D6:E6.
    ed.update(cx, |e, cx| e.grid_goto_address("C2", cx));
    keys(&ed, cx, "escape v j y");
    ed.update(cx, |e, cx| e.grid_goto_address("D6", cx));
    keys(&ed, cx, "z shift-p");
    submit(&ed, cx, "transpose");
    assert_eq!(source(&ed, cx, 5, 3), "=B6+C6");
    assert_eq!(source(&ed, cx, 5, 4), "=C6/D6");
}

#[gpui::test]
fn paste_values_and_formulas_to_values_keep_spills_whole(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b,c\n1,,\n2,,\n3,,\n", false);
    scheme(&ed, cx, r#"(grid-set-cell 1 1 "=SEQUENCE(3,1,0.1,0.1)")"#);
    assert_eq!(cell(&ed, cx, 3, 1), "0.3", "spilled, shown to 15 digits");
    // Copy the spill range B2:B4, paste values at C2: every value, exact.
    ed.update(cx, |e, cx| e.grid_goto_address("B2", cx));
    keys(&ed, cx, "shift-down shift-down alt-w");
    ed.update(cx, |e, cx| e.grid_goto_address("C2", cx));
    keys(&ed, cx, "ctrl-c ctrl-y");
    assert_eq!(
        (
            source(&ed, cx, 1, 2),
            source(&ed, cx, 2, 2),
            source(&ed, cx, 3, 2)
        ),
        ("0.1".into(), "0.2".into(), "0.30000000000000004".into())
    );
    // Spilled cells alone (no anchor) aren't converted: that would block it.
    ed.update(cx, |e, cx| e.grid_goto_address("B3", cx));
    keys(&ed, cx, "shift-down ctrl-c ctrl-x v");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("No formulas"), "{}", e.status)
    });
    // With the anchor: the whole array becomes values, as one undo step.
    ed.update(cx, |e, cx| e.grid_goto_address("B2", cx));
    keys(&ed, cx, "shift-down shift-down ctrl-c ctrl-x v");
    assert!(!is_formula_cell(&ed, cx, 1, 1));
    assert_eq!(
        (
            source(&ed, cx, 1, 1),
            source(&ed, cx, 2, 1),
            source(&ed, cx, 3, 1)
        ),
        ("0.1".into(), "0.2".into(), "0.30000000000000004".into())
    );
    keys(&ed, cx, "ctrl-/");
    assert!(is_formula_cell(&ed, cx, 1, 1));
    assert_eq!(
        (source(&ed, cx, 2, 1), cell(&ed, cx, 2, 1)),
        ("".into(), "0.2".into())
    );
}
