use super::*;

#[gpui::test]
fn typed_formulas_show_results_and_recalculate(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    // D2 (row 1, col 3) = B2*2 with B2 = 3.
    keys(&ed, cx, "j l l l c = b 2 * 2 escape");
    assert_eq!(cell(&ed, cx, 1, 3), "6");
    assert_eq!(
        source(&ed, cx, 1, 3),
        "=B2*2",
        "stored canonically, upper-cased"
    );
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.bar_text().1, "=B2*2", "the formula bar shows the formula");
    });
    // Editing the input recalculates.
    keys(&ed, cx, "h h c 1 0 escape");
    assert_eq!(cell(&ed, cx, 1, 3), "20");
    // A range over the column.
    keys(&ed, cx, "j j j l l c = s u m ( b : b ) escape");
    assert_eq!(
        cell(&ed, cx, 4, 3),
        "29",
        "10 + 007 + 12; qty header text skipped"
    );
    // Undo the input edit: everything downstream follows.
    keys(&ed, cx, "u u");
    assert_eq!(cell(&ed, cx, 1, 3), "6");
    // Editing a formula cell edits its formula text.
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "a + 1 escape");
    assert_eq!(source(&ed, cx, 1, 3), "=B2*2+1");
    assert_eq!(cell(&ed, cx, 1, 3), "7");
}

#[gpui::test]
fn structural_edits_rewrite_references(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l l l c = b 2 * 2 escape");
    // Insert a row above row 2: the formula moves to D3 and reads B3.
    keys(&ed, cx, "shift-o");
    assert_eq!(source(&ed, cx, 2, 3), "=B3*2");
    assert_eq!(cell(&ed, cx, 2, 3), "6");
    // One undo restores both the row and the reference.
    keys(&ed, cx, "u");
    assert_eq!(source(&ed, cx, 1, 3), "=B2*2");
    // Deleting the referenced row leaves #REF! (D3 = B2; delete row 2).
    ed.update(cx, |e, cx| e.grid_goto_address("D3", cx));
    keys(&ed, cx, "c = b 2 escape");
    ed.update(cx, |e, cx| e.grid_goto_address("A2", cx));
    keys(&ed, cx, "d d");
    assert_eq!(source(&ed, cx, 1, 3), "=#REF!");
    assert_eq!(cell(&ed, cx, 1, 3), "#REF!");
}

#[gpui::test]
fn formula_errors_and_cycles(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l l l c = d 2 + 1 escape");
    assert_eq!(cell(&ed, cx, 1, 3), "#CIRC!");
    keys(&ed, cx, "c = s u m ( escape");
    assert_eq!(cell(&ed, cx, 1, 3), "#ERROR!");
    keys(&ed, cx, "c = 1 / 0 escape");
    assert_eq!(cell(&ed, cx, 1, 3), "#DIV/0!");
    keys(&ed, cx, "c ' = 1 + 1 escape");
    assert_eq!(cell(&ed, cx, 1, 3), "=1+1", "an apostrophe makes it text");
}

#[gpui::test]
fn loaded_csv_equals_text_is_not_a_formula(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n=1+1,2\n", true);
    assert_eq!(cell(&ed, cx, 1, 0), "=1+1");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.grid.as_ref().unwrap().formulas.formula_count(), 0);
    });
}

#[gpui::test]
fn csv_with_formulas_must_be_saved_as_xlsx(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, "j l l l c = b 2 * 2 escape");
    // C-x C-s offers Save As .xlsx instead of writing the CSV.
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::SaveBuffer, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(matches!(
            e.minibuffer.as_ref().map(|m| &m.purpose),
            Some(MinibufferPurpose::GridSaveAsXlsx)
        ));
    });
    ed.update(cx, |e, _| e.minibuffer = None);
    // Paths that can't prompt refuse rather than write formula text.
    let ok = ed.update(cx, |e, cx| e.save_all_modified(true, cx));
    assert!(!ok, "quit-time save refuses a CSV with formulas");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        CSV,
        "the CSV is untouched"
    );
    // Save As .xlsx: the buffer now visits it, the CSV stays as it was.
    let xlsx = path.with_extension("xlsx");
    ed.update(cx, |e, cx| e.grid_save_as_xlsx(&xlsx.to_string_lossy(), cx));
    settle(&ed, cx);
    assert!(xlsx.exists());
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.path.as_deref(), Some(xlsx.as_path()));
        assert_eq!(e.active.name, "data.xlsx");
        assert!(!e.active.modified);
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CSV);
    // The .xlsx reads back with the formula and its value.
    let book = sheets::xlsx::read(&std::fs::read(&xlsx).unwrap()).unwrap();
    let f = book.sheets[0]
        .cells
        .iter()
        .find(|c| (c.row, c.col) == (1, 3))
        .unwrap();
    assert_eq!(
        f.formula,
        Some(sheets::xlsx::XFormula::Normal("B2*2".into()))
    );
    assert_eq!(f.value, sheets::xlsx::XValue::Number(6.0));
    let text = book.sheets[0]
        .cells
        .iter()
        .find(|c| (c.row, c.col) == (2, 1))
        .unwrap();
    assert_eq!(
        text.value,
        sheets::xlsx::XValue::Text("007".into()),
        "kept as typed"
    );
    // Further saves write the .xlsx in place.
    keys(&ed, cx, "c 5 escape");
    save(&ed, cx);
    ed.read_with(cx, |e, _| assert!(!e.active.modified));
}

#[gpui::test]
fn xlsx_files_open_with_formulas(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "a\n1\n", true);
    // Write an .xlsx beside the CSV and open it.
    let x = path.with_extension("xlsx");
    let cells = [
        (0, 0, sheets::xlsx::XValue::Text("n".into()), None),
        (1, 0, sheets::xlsx::XValue::Number(4.0), None),
        (2, 0, sheets::xlsx::XValue::Number(0.0), Some("A2*A2")),
    ];
    let bytes = sheets::xlsx::write(
        "Data",
        cells.iter().map(|(r, c, v, f)| sheets::xlsx::WriteCell {
            row: *r,
            col: *c,
            value: v,
            formula: *f,
            array: None,
            style: None,
        }),
        false,
    );
    std::fs::write(&x, bytes).unwrap();
    let b = std::fs::read(&x).unwrap();
    ed.update(cx, |e, cx| {
        e.open_grid("data.xlsx".into(), x.clone(), b, cx)
    });
    settle(&ed, cx);
    assert_eq!(cell(&ed, cx, 2, 0), "16", "recalculated on open");
    assert_eq!(source(&ed, cx, 2, 0), "=A2*A2");
}

#[gpui::test]
fn dynamic_arrays_spill_block_and_round_trip_through_xlsx(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "n,v\nb,3\na,1\nc,2\n", true);
    ed.update(cx, |e, cx| e.grid_goto_address("D1", cx));
    keys(&ed, cx, "c = s o r t ( a 2 : b 4 , 2 ) escape");
    // Sorted by v, spilled over D1:E3.
    let shown = |ed: &Entity<Editor>, cx: &mut TestAppContext| -> Vec<String> {
        (0..3)
            .flat_map(|r| [cell(ed, cx, r, 3), cell(ed, cx, r, 4)])
            .collect()
    };
    assert_eq!(shown(&ed, cx), ["a", "1", "c", "2", "b", "3"]);
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let spill = g.cursor_spill().expect("the anchor's spill is outlined");
        assert_eq!((spill.r0, spill.c0, spill.r1, spill.c1), (0, 3, 2, 4));
    });
    // A spilled cell holds no formula; the bar shows the anchor's, greyed.
    ed.update(cx, |e, cx| e.grid_goto_address("E2", cx));
    assert_eq!(source(&ed, cx, 1, 4), "");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.bar_text().1, "=SORT(A2:B4,2)");
        assert!(g.bar_ghost());
        assert_eq!(g.cursor_spill().map(|s| (s.r0, s.c0)), Some((0, 3)));
    });
    // `A1#` follows the spill.
    ed.update(cx, |e, cx| e.grid_goto_address("G1", cx));
    keys(&ed, cx, "c = s u m ( d 1 # ) escape");
    assert_eq!(cell(&ed, cx, 0, 6), "6");
    // Typing into the range blocks it; undoing re-spills.
    ed.update(cx, |e, cx| e.grid_goto_address("D3", cx));
    keys(&ed, cx, "c x escape");
    assert_eq!(cell(&ed, cx, 0, 3), "#SPILL!");
    assert_eq!(cell(&ed, cx, 1, 4), "");
    assert_eq!(cell(&ed, cx, 0, 6), "#SPILL!");
    keys(&ed, cx, "u");
    assert_eq!(shown(&ed, cx), ["a", "1", "c", "2", "b", "3"]);
    assert_eq!(cell(&ed, cx, 0, 6), "6");

    // Saved as Excel 365 writes a dynamic array: an array formula over the
    // spill range with the dynamic-array cell metadata, spilled values cached.
    let xlsx = path.with_extension("xlsx");
    ed.update(cx, |e, cx| e.grid_save_as_xlsx(&xlsx.to_string_lossy(), cx));
    settle(&ed, cx);
    let bytes = std::fs::read(&xlsx).unwrap();
    let book = sheets::xlsx::read(&bytes).unwrap();
    assert!(book.not_preserved.is_empty(), "{:?}", book.not_preserved);
    let at = |r: usize, c: usize| {
        book.sheets[0]
            .cells
            .iter()
            .find(|x| (x.row, x.col) == (r, c))
            .unwrap()
            .clone()
    };
    assert_eq!(
        at(0, 3).formula,
        Some(sheets::xlsx::XFormula::Dynamic {
            text: "_xlfn._xlws.SORT(A2:B4,2)".into(),
            range: "D1:E3".into()
        })
    );
    assert_eq!(at(0, 3).value, sheets::xlsx::XValue::Text("a".into()));
    assert_eq!(at(1, 4).formula, None);
    assert_eq!(at(1, 4).value, sheets::xlsx::XValue::Number(2.0));
    assert_eq!(
        at(0, 6).formula,
        Some(sheets::xlsx::XFormula::Dynamic {
            text: "SUM(_xlfn.ANCHORARRAY(D1))".into(),
            range: "G1".into()
        })
    );
    // And it opens as it was: the anchor's formula spills again.
    ed.update(cx, |e, cx| {
        e.open_grid("again.xlsx".into(), xlsx.clone(), bytes, cx)
    });
    settle(&ed, cx);
    assert_eq!(shown(&ed, cx), ["a", "1", "c", "2", "b", "3"]);
    assert_eq!(source(&ed, cx, 0, 3), "=SORT(A2:B4,2)");
    assert_eq!(source(&ed, cx, 1, 4), "", "the cached values give way");
    assert_eq!(source(&ed, cx, 0, 6), "=SUM(D1#)");
    assert_eq!(cell(&ed, cx, 0, 6), "6");
}

#[gpui::test]
fn xlsx_formulas_from_before_dynamic_arrays_keep_intersecting(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "a\n1\n", true);
    let x = path.with_extension("xlsx");
    let cells = [
        (0, 0, sheets::xlsx::XValue::Number(1.0), None),
        (1, 0, sheets::xlsx::XValue::Number(2.0), None),
        (2, 0, sheets::xlsx::XValue::Number(3.0), None),
        (1, 1, sheets::xlsx::XValue::Number(20.0), Some("A1:A3*10")),
        (1, 2, sheets::xlsx::XValue::Number(6.0), Some("SUM(A1:A3)")),
    ];
    let bytes = sheets::xlsx::write(
        "Data",
        cells.iter().map(|(r, c, v, f)| sheets::xlsx::WriteCell {
            row: *r,
            col: *c,
            value: v,
            formula: *f,
            array: None,
            style: None,
        }),
        false,
    );
    std::fs::write(&x, &bytes).unwrap();
    ed.update(cx, |e, cx| {
        e.open_grid("old.xlsx".into(), x.clone(), bytes, cx)
    });
    settle(&ed, cx);
    // `@` where the old formula intersected: one value, no spill.
    assert_eq!(source(&ed, cx, 1, 1), "=@A1:A3*10");
    assert_eq!(cell(&ed, cx, 1, 1), "20");
    assert_eq!(cell(&ed, cx, 2, 1), "");
    assert_eq!(source(&ed, cx, 1, 2), "=SUM(A1:A3)");
    // Saved back the old way.
    save(&ed, cx);
    let book = sheets::xlsx::read(&std::fs::read(&x).unwrap()).unwrap();
    let b2 = book.sheets[0]
        .cells
        .iter()
        .find(|c| (c.row, c.col) == (1, 1))
        .unwrap();
    assert_eq!(
        b2.formula,
        Some(sheets::xlsx::XFormula::Normal("A1:A3*10".into()))
    );
}

#[gpui::test]
fn scheme_functions_in_formulas(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(begin (define-grid-helper (twice x) (* 2 x)) (define-grid-function (QUAD x) (twice (twice x))))",
    );
    keys(&ed, cx, "j l l l c = q u a d ( b 2 ) + 1 escape");
    // The call runs on the grid-function interpreter; wait for its result.
    let mut shown = String::new();
    for _ in 0..400 {
        settle(&ed, cx);
        shown = cell(&ed, cx, 1, 3);
        if shown != "#CALC!" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let status = ed.read_with(cx, |e, _| e.status.to_string());
    let msgs = ed.read_with(cx, |e, _| e.messages.join(" | "));
    assert_eq!(
        shown, "13",
        "QUAD(3)+1 via a helper; status: {status}; messages: {msgs}"
    );
    // The cursor cell's formula is readable from Scheme.
    assert_eq!(eval(&ed, cx, "(grid-formula)"), "\"=QUAD(B2)+1\"");
}

#[gpui::test]
fn point_mode_completion_and_hints(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    // `=` then arrows point at cells; shift extends to a range.
    keys(&ed, cx, "c = left left");
    assert_eq!(
        ed.read_with(cx, |e, _| e
            .active
            .grid
            .as_ref()
            .unwrap()
            .view
            .edit
            .as_ref()
            .unwrap()
            .text
            .clone()),
        "=B2"
    );
    keys(&ed, cx, "escape");
    assert_eq!(cell(&ed, cx, 1, 3), "3");
    keys(&ed, cx, "c = s u m i");
    // An LSP-style dropdown lists the matching functions.
    let names = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            let g = e.active.grid.as_ref().unwrap();
            let c = g.view.edit.as_ref().unwrap().completion.clone();
            c.map(|c| (c.names, c.selected))
        })
    };
    let (list, sel) = names(&ed, cx).expect("dropdown open");
    assert_eq!(list, ["SUMIF", "SUMIFS"]);
    assert_eq!(sel, 0);
    // Down moves the highlight; Tab inserts it and opens the call.
    keys(&ed, cx, "down tab");
    let text = ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        g.view.edit.as_ref().unwrap().text.clone()
    });
    assert_eq!(text, "=SUMIFS(");
    assert!(names(&ed, cx).is_none(), "closed after accepting");
    // Escape closes it without leaving the edit; typing reopens it.
    keys(&ed, cx, "ctrl-u = s u escape");
    assert!(names(&ed, cx).is_none());
    ed.read_with(cx, |e, _| assert!(e.grid_editing(), "still editing"));
    keys(&ed, cx, "m");
    assert!(names(&ed, cx).is_some());
    keys(&ed, cx, "ctrl-u = s u m i f ( left");
    let hint = ed.read_with(cx, |e, _| e.status.to_string());
    assert_eq!(hint, "SUMIF(«range», criteria, [sum_range])");
    keys(&ed, cx, "shift-up shift-up , \" > 5 \" ) escape");
    assert_eq!(source(&ed, cx, 1, 3), "=SUMIF(C1:C2,\">5\")");
}

#[gpui::test]
fn show_formulas_and_trace(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "c = b 2 + b 3 escape");
    keys(&ed, cx, "g `");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.shown_text(1, 3), "=B2+B3");
    });
    keys(&ed, cx, "g `");
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "g [");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let cell = sheets::grid::view::CellRange::cell;
        assert_eq!(g.view.trace, vec![cell((1, 1)), cell((2, 1))]);
    });
    ed.update(cx, |e, cx| e.grid_goto_address("B3", cx));
    keys(&ed, cx, "g ]");
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active.grid.as_ref().unwrap().view.trace,
            vec![sheets::grid::view::CellRange::cell((1, 3))]
        );
    });
}

#[gpui::test]
fn enter_closes_open_parentheses(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    ed.update(cx, |e, cx| e.grid_goto_address("D2", cx));
    keys(&ed, cx, "c = s u m ( b 3 , b 4 enter");
    assert_eq!(source(&ed, cx, 1, 3), "=SUM(B3,B4)");
    assert_eq!(cell(&ed, cx, 1, 3), "19", "007 + 12");
    // The same with point mode: arrows insert the references.
    ed.update(cx, |e, cx| e.grid_goto_address("D3", cx));
    keys(&ed, cx, "c = s u m ( left left , left left down enter");
    assert_eq!(source(&ed, cx, 2, 3), "=SUM(B3,B4)");
}

#[gpui::test]
fn formatting_by_hand_cycles_undoes_and_follows_sorts(cx: &mut TestAppContext) {
    use sheets::grid::cellfmt::color_index;
    let (ed, path) = setup(cx, NUMS, false);
    let red = color_index("red");
    let orange = color_index("orange");
    // B2 (n = 1): bold, then two steps of text color, then a fill.
    keys(&ed, cx, "ctrl-n ctrl-f alt-o b alt-o c alt-o c alt-o f");
    let f = fmt(&ed, cx, 1, 1);
    assert!(f.bold);
    assert_eq!(f.text, orange);
    assert_eq!(f.fill, red);
    assert!(ed.read_with(cx, |e, _| e.status.contains("Fill: red")));
    // Each command is one undo step.
    keys(&ed, cx, "ctrl-/");
    assert_eq!(fmt(&ed, cx, 1, 1).fill, None);
    keys(&ed, cx, "ctrl-/");
    assert_eq!(fmt(&ed, cx, 1, 1).text, red);
    keys(&ed, cx, "ctrl-shift-/");
    assert_eq!(fmt(&ed, cx, 1, 1).text, orange);
    // A selection takes the cursor cell's next state: B2 is bold, so the
    // column goes not-bold.
    keys(&ed, cx, "shift-down shift-down alt-o b");
    assert!(!fmt(&ed, cx, 1, 1).bold && !fmt(&ed, cx, 3, 1).bold);
    keys(&ed, cx, "ctrl-/");
    assert!(fmt(&ed, cx, 1, 1).bold && !fmt(&ed, cx, 2, 1).bold);
    // Sorting n descending moves B2's row (n = 1) to the bottom, formatting
    // and all; undoing the sort brings it back.
    keys(&ed, cx, "escape ctrl-c ctrl-r");
    assert_eq!(cell(&ed, cx, 4, 1), "1");
    assert!(fmt(&ed, cx, 4, 1).bold);
    assert!(!fmt(&ed, cx, 1, 1).bold);
    keys(&ed, cx, "ctrl-/");
    assert!(fmt(&ed, cx, 1, 1).bold);
    // Deleting the row takes its formatting with it.
    keys(&ed, cx, "ctrl-c ctrl-k");
    assert_eq!(cell(&ed, cx, 1, 1), "5");
    assert!(fmt(&ed, cx, 1, 1).is_plain());
    // From Scheme, as one undo step per batch; bad colors are reported.
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell-fill-color 2 \"A\" 'yellow)
                (grid-set-cell-text-color 2 \"A\" \"blue\"))",
    );
    assert_eq!(fmt(&ed, cx, 2, 0).fill, color_index("yellow"));
    assert_eq!(fmt(&ed, cx, 2, 0).text, color_index("blue"));
    keys(&ed, cx, "ctrl-/");
    assert!(fmt(&ed, cx, 2, 0).is_plain());
    scheme(&ed, cx, "(grid-set-cell-text-color 0 0 'teal)");
    assert!(ed.read_with(cx, |e, _| e.status.contains("unknown color")));
    // Formatting never reaches the file.
    keys(&ed, cx, "ctrl-x ctrl-s");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "item,n,day\nb,5,Tue\nc,3,Wed\nd,8,Thu\n"
    );
}

#[gpui::test]
fn evil_formatting_keys_and_repeat(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, true);
    keys(&ed, cx, "j g b alt-o f . .");
    let f = fmt(&ed, cx, 1, 0);
    assert!(f.bold);
    assert_eq!(
        f.fill,
        sheets::grid::cellfmt::color_index("yellow"),
        "three steps"
    );
    keys(&ed, cx, "alt-o d");
    assert!(fmt(&ed, cx, 1, 0).is_plain());
}

#[gpui::test]
fn xlsx_sheets_list_and_open_as_buffers(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, NUMS, true);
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
    let name = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| e.active.name.clone())
    };
    assert_eq!(
        eval(&ed, cx, "(grid-sheets)"),
        "(\"First\" \"Second\" \"Third\")"
    );
    assert_eq!(eval(&ed, cx, "(grid-current-sheet)"), "\"First\"");
    // Another sheet opens as its own buffer, matched without case.
    scheme(&ed, cx, "(grid-open-sheet \"second\")");
    assert_eq!(name(&ed, cx), "multi.xlsx<Second>");
    assert_eq!(cell(&ed, cx, 0, 0), "two");
    assert_eq!(eval(&ed, cx, "(grid-current-sheet)"), "\"Second\"");
    scheme(&ed, cx, "(grid-open-sheet \"Third\")");
    assert_eq!(cell(&ed, cx, 0, 0), "three");
    // From a sheet buffer: the first sheet is the file's own buffer, and an
    // open sheet buffer is reused.
    scheme(&ed, cx, "(grid-open-sheet \"First\")");
    assert_eq!(name(&ed, cx), "multi.xlsx");
    let buffers = ed.read_with(cx, |e, _| e.inactive.len());
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    assert_eq!(name(&ed, cx), "multi.xlsx<Second>");
    assert_eq!(ed.read_with(cx, |e, _| e.inactive.len()), buffers);
    // `g t` picks a sheet with Helm (typed text and RET reach Helm through
    // the platform's input path, so they're fed to it directly here).
    keys(&ed, cx, "g t");
    ed.update(cx, |e, cx| {
        assert_eq!(e.helm_match_count(), 3);
        e.helm_input("thi", cx);
        e.helm_accept(cx);
    });
    settle(&ed, cx);
    assert_eq!(name(&ed, cx), "multi.xlsx<Third>");
    scheme(&ed, cx, "(grid-open-sheet \"Nope\")");
    assert!(ed.read_with(cx, |e, _| e.status.contains("No sheet named")));
    // A CSV has no sheets.
    scheme(&ed, cx, "(switch-to-buffer \"data.csv\")");
    assert_eq!(eval(&ed, cx, "(grid-sheets)"), "()");
}

#[gpui::test]
fn formulas_read_other_sheets_live(cx: &mut TestAppContext) {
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
    // From the file: the other sheets' saved values.
    scheme(
        &ed,
        cx,
        "(grid-set-cells (list (list 1 0 \"=Second!A1&\\\"+\\\"&'Third'!A1\")
                               (list 2 0 \"=Nope!A1\")))",
    );
    assert_eq!(cell(&ed, cx, 1, 0), "two+three");
    assert_eq!(cell(&ed, cx, 2, 0), "#REF!");
    // Edit Second in its own buffer: First follows, unsaved, and a formula
    // on Second can read First back.
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    scheme(
        &ed,
        cx,
        "(grid-set-cells (list (list 0 0 \"2\") (list 0 1 \"=First!A1\")))",
    );
    assert_eq!(cell(&ed, cx, 0, 1), "one");
    let first = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            let d = e.inactive.iter().find(|d| d.name == "multi.xlsx").unwrap();
            d.grid.as_ref().unwrap().cell(1, 0).to_string()
        })
    };
    assert_eq!(first(&ed, cx), "2+three");
    // And back the other way: editing First updates Second's B1.
    scheme(&ed, cx, "(grid-open-sheet \"First\")");
    scheme(&ed, cx, "(grid-set-cell 0 0 \"uno\")");
    let second_b1 = ed.read_with(cx, |e, _| {
        let d = e
            .inactive
            .iter()
            .find(|d| d.name == "multi.xlsx<Second>")
            .unwrap();
        d.grid.as_ref().unwrap().cell(0, 1).to_string()
    });
    assert_eq!(second_b1, "uno");
}
