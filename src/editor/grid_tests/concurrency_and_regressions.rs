use super::*;

#[gpui::test]
fn mcp_buffer_text_shows_a_grid(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "item,n\na,1\nb,2\n", false);
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cells (list (list 3 0 \"total\") (list 3 1 \"=SUM(B2:B3)\")
                                      (list 1 0 \"x\ty\")))
                (grid-set-cell-bold 3 1 #t) (grid-set-cell-fill-color 3 1 'yellow))",
    );
    keys(&ed, cx, "ctrl-n shift-right");
    let text = ed.read_with(cx, |e, _| {
        e.mcp_buffer_text(None, None, None, true).unwrap()
    });
    for want in [
        "lines: 4  bytes: 0",
        "grid: 4 rows x 2 columns, header row: yes",
        "cursor: B2 (row 1, column 1, 0-based)  selection: A2:B2",
        "---\n\tA\tB\n1\titem\tn\n2\tx\\ty\t1\n3\tb\t2\n4\ttotal\t3\n",
        "--- formulas (cell: formula)\nB4: =SUM(B2:B3)\n",
        "--- formatting (cell: bold, text color, fill, number format, wrap)\nB4: bold, none, yellow, General, no wrap\n",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    // A row range picks rows.
    let part = ed.read_with(cx, |e, _| {
        e.mcp_buffer_text(None, Some((1, 2)), None, false).unwrap()
    });
    assert!(part.contains("showing rows 1..2 of 4"), "{part}");
    assert!(
        part.contains("\n2\tx\\ty\t1\n") && !part.contains("total"),
        "{part}"
    );
    // tail_lines picks the last N rows.
    let tail = ed.read_with(cx, |e, _| {
        e.mcp_buffer_text(None, None, Some(1), false).unwrap()
    });
    assert!(tail.contains("showing rows 3..4 of 4"), "{tail}");
    assert!(
        tail.contains("\n4\ttotal\t3\n") && !tail.contains("item"),
        "{tail}"
    );

    // Cell-level and column-level number formats render in displayed cells.
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell-number-format 1 1 \"currency\")
                (grid-set-cell-number-format 2 1 \"percent\"))",
    );
    let formatted = ed.read_with(cx, |e, _| {
        e.mcp_buffer_text(None, None, None, true).unwrap()
    });
    assert!(formatted.contains("\n2\tx\\ty\t$1.00\n"), "{formatted}");
    assert!(formatted.contains("\n3\tb\t200.00%\n"), "{formatted}");
}
#[gpui::test]
fn write_during_background_load_is_refused(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let big = path.with_file_name("big.csv");
    let mut s = String::from("id,text\n");
    let mut i = 0;
    while s.len() < 3 * 1024 * 1024 {
        s.push_str(&format!("{i},some longish filler text for row {i}\n"));
        i += 1;
    }
    std::fs::write(&big, &s).unwrap();
    let target = big.to_string_lossy().into_owned();
    ed.update(cx, |e, cx| {
        e.open_grid("big.csv".into(), big.clone(), s.clone().into_bytes(), cx);
        assert!(e.active.grid.as_ref().unwrap().loading.is_some());
        e.write_buffer_to(&target, cx);
    });
    settle(&ed, cx);
    let after = std::fs::read_to_string(&big).unwrap();
    assert_eq!(
        after.lines().count(),
        s.lines().count(),
        "file truncated to {} lines",
        after.lines().count()
    );
}

#[gpui::test]
fn kill_to_row_end_marks_the_buffer_modified(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    keys(&ed, cx, "down ctrl-k");
    assert_eq!(cell(&ed, cx, 1, 0), "");
    ed.read_with(cx, |e, _| {
        assert!(e.active.modified, "buffer not marked modified after C-k")
    });
}

#[gpui::test]
fn undoing_a_column_move_restores_widths(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-column-width 0 200)");
    keys(&ed, cx, "alt-right ctrl-/");
    assert_eq!(cell(&ed, cx, 0, 0), "name");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(
            (g.view.cols.size(0), g.view.cols.size(1)),
            (200.0, sheets::grid::view::DEFAULT_COL_WIDTH)
        );
    });
}

#[gpui::test]
fn column_moves_carry_hidden_flags(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-column-hidden 1 #t)");
    keys(&ed, cx, "alt-right");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let (_, c) = g.view.cursor;
        let hidden: Vec<usize> = g.view.cols.hidden().collect();
        assert_eq!(
            g.cell(0, hidden[0]),
            "qty",
            "hidden flag now on {:?}",
            g.cell(0, hidden[0])
        );
        assert!(g.view.cols.shown(c), "cursor sits on hidden column {c}");
    });
}

#[gpui::test]
fn deleting_a_column_keeps_hidden_flags_on_their_data(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-column-hidden 1 #t)");
    keys(&ed, cx, "ctrl-c alt-k");
    assert_eq!(cell(&ed, cx, 0, 1), "note");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert!(
            g.view.cols.shown(1),
            "'note' is now hidden though the user hid 'qty'"
        );
    });
}

#[gpui::test]
fn scheme_batch_with_formatting_is_one_undo_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell 1 0 \"X\") (grid-set-cell-bold 1 0 #t) (grid-set-cell 2 0 \"Y\"))",
    );
    keys(&ed, cx, "ctrl-/");
    assert_eq!(cell(&ed, cx, 2, 0), "pear");
    assert_eq!(
        cell(&ed, cx, 1, 0),
        "apple",
        "one undo should undo the whole batch"
    );
}

#[gpui::test]
fn scheme_batch_with_a_resize_is_one_undo_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell 1 0 \"X\") (grid-set-column-width 0 150))",
    );
    keys(&ed, cx, "ctrl-/");
    assert_eq!(
        cell(&ed, cx, 1, 0),
        "apple",
        "one undo should undo the whole batch"
    );
}

#[gpui::test]
fn typed_edit_after_a_scheme_batch_is_its_own_undo_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-cell 3 0 \"S\")");
    keys(&ed, cx, "Z enter");
    assert_eq!(cell(&ed, cx, 0, 0), "Z");
    keys(&ed, cx, "ctrl-/");
    assert_eq!(cell(&ed, cx, 0, 0), "name");
    assert_eq!(
        cell(&ed, cx, 3, 0),
        "S",
        "undoing the typed edit also undid the Scheme edit"
    );
}

#[gpui::test]
fn revert_drops_positional_narrowing(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, "j j z n");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert!(g.row_shown(2) && !g.row_shown(1));
    });
    std::fs::write(
        &path,
        "name,qty,note\nkiwi,1,\napple,3,x\npear,007,\nfig,12,ok\n",
    )
    .unwrap();
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::RevertBuffer, cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let shown: Vec<String> = (1..5)
            .filter(|&r| g.row_shown(r))
            .map(|r| g.cell(r, 0).to_string())
            .collect();
        assert!(
            g.filters.is_empty(),
            "narrowing kept across revert; shows {shown:?} (was pear)"
        );
    });
}

#[gpui::test]
fn same_named_workbooks_get_their_own_sheet_buffers(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, NUMS, false);
    let dir_a = path.parent().unwrap().join("a");
    let dir_b = path.parent().unwrap().join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let a = dir_a.join("multi.xlsx");
    let b = dir_b.join("multi.xlsx");
    for p in [&a, &b] {
        std::fs::write(
            p,
            include_bytes!("../../../crates/sheets/src/xlsx/testdata/pkg/multi.xlsx").as_slice(),
        )
        .unwrap();
    }
    for p in [&a, &b] {
        let p = p.clone();
        ed.update(cx, |e, cx| {
            e.open_grid(
                "multi.xlsx".into(),
                p.clone(),
                std::fs::read(&p).unwrap(),
                cx,
            );
        });
        settle(&ed, cx);
        scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    }
    let src = ed.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().xlsx.source.clone()
    });
    assert_eq!(
        src.as_deref(),
        Some(b.as_path()),
        "b's sheet shows a's buffer"
    );
}

#[gpui::test]
fn a_far_away_write_is_refused_not_allocated(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    scheme(&ed, cx, "(grid-set-cell 1099511627776 0 \"x\")");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.grid.as_ref().unwrap().used(), (5, 3));
        assert!(e.status.contains("Not written"), "{}", e.status);
    });
}

#[gpui::test]
fn stepping_past_the_first_row_or_column_selects_it(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    let sel = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            let g = e.active.grid.as_ref().unwrap();
            g.view.anchor.map(|_| {
                let r = g.view.selection(g.used());
                (r.r0, r.c0, r.r1, r.c1)
            })
        })
    };
    keys(&ed, cx, "l k");
    assert_eq!(cursor(&ed, cx), (0, 1));
    assert_eq!(
        sel(&ed, cx),
        Some((0, 1, 3, 1)),
        "k on row 1 selects the column"
    );
    keys(&ed, cx, "j");
    assert_eq!(
        (cursor(&ed, cx), sel(&ed, cx)),
        ((0, 1), None),
        "j steps back off it"
    );
    keys(&ed, cx, "j h h");
    assert_eq!(cursor(&ed, cx), (1, 0));
    assert_eq!(
        sel(&ed, cx),
        Some((1, 0, 1, 2)),
        "h on column A selects the row"
    );
    keys(&ed, cx, "l");
    assert_eq!((cursor(&ed, cx), sel(&ed, cx)), ((1, 0), None));
    keys(&ed, cx, "up up");
    assert_eq!(sel(&ed, cx), Some((0, 0, 3, 0)), "arrow keys too");
    keys(&ed, cx, "down down");
    assert_eq!((cursor(&ed, cx), sel(&ed, cx)), ((1, 0), None));
    // Across a selected column, h/l take in the neighbouring columns.
    keys(&ed, cx, "k k l");
    assert_eq!(sel(&ed, cx), Some((0, 0, 3, 1)), "l adds column B");
    keys(&ed, cx, "l h");
    assert_eq!(sel(&ed, cx), Some((0, 0, 3, 1)), "h gives it back");
    keys(&ed, cx, "h h");
    assert_eq!(sel(&ed, cx), Some((0, 0, 3, 0)), "h stops at column A");
    keys(&ed, cx, "j");
    assert_eq!((cursor(&ed, cx), sel(&ed, cx)), ((0, 0), None));
    // Across a selected row, j/k take in the neighbouring rows.
    keys(&ed, cx, "j h j j");
    assert_eq!(sel(&ed, cx), Some((1, 0, 3, 2)), "j adds rows 3 and 4");
    keys(&ed, cx, "k k k k");
    assert_eq!(sel(&ed, cx), Some((0, 0, 1, 2)), "k grows the other way");
    keys(&ed, cx, "l");
    assert_eq!((cursor(&ed, cx), sel(&ed, cx)), ((0, 0), None));
}

#[gpui::test]
fn hiding_columns_is_an_undo_step_in_order_with_inserts(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    let hidden = |ed: &Entity<Editor>, cx: &mut TestAppContext| -> Vec<usize> {
        ed.read_with(cx, |e, _| {
            e.active.grid.as_ref().unwrap().view.cols.hidden().collect()
        })
    };
    // A width, so the insert records the layout.
    scheme(&ed, cx, "(grid-set-column-width 0 150)");
    scheme(&ed, cx, "(grid-insert-columns 0 1)");
    scheme(&ed, cx, "(grid-set-column-hidden 2 #t)");
    // Undo goes back one step at a time: the hide, then the insert.
    keys(&ed, cx, "ctrl-/");
    assert_eq!(hidden(&ed, cx), Vec::<usize>::new());
    assert_eq!(cell(&ed, cx, 0, 0), "");
    keys(&ed, cx, "ctrl-/");
    assert_eq!(cell(&ed, cx, 0, 0), "name");
    assert_eq!(hidden(&ed, cx), Vec::<usize>::new());
    // And redo replays both.
    keys(&ed, cx, "ctrl-shift-/ ctrl-shift-/");
    assert_eq!(cell(&ed, cx, 0, 0), "");
    assert_eq!(hidden(&ed, cx), vec![2]);
}

#[gpui::test]
fn regression_sheet_buffer_write_over_its_workbook(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, NUMS, true);
    let book = path.with_file_name("multi.xlsx");
    let orig = include_bytes!("../../../crates/sheets/src/xlsx/testdata/pkg/multi.xlsx").to_vec();
    std::fs::write(&book, &orig).unwrap();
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
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    let lossy = ed.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().xlsx.lossy.clone()
    });
    eprintln!("lossy: {lossy:?}");
    let target = book.to_string_lossy().to_string();
    ed.update(cx, |e, cx| e.write_buffer_to(&target, cx));
    settle(&ed, cx);
    let after = sheets::xlsx::read(&std::fs::read(&book).unwrap()).unwrap();
    let names: Vec<String> = after.sheets.iter().map(|s| s.name.clone()).collect();
    assert_eq!(
        names,
        ["First", "Second", "Third"],
        "workbook overwritten by one sheet"
    );
}

#[gpui::test]
fn regression_structural_edit_persists_moved_layout(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-column-hidden 2 #t)");
    scheme(&ed, cx, "(grid-delete-columns 0 1)");
    let mem: Vec<usize> = ed.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().view.cols.hidden().collect()
    });
    assert_eq!(mem, vec![1]);
    save(&ed, cx);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().lines().next(),
        Some("qty,note")
    );
    // Visit the saved file afresh: its layout comes from the sidecar.
    let ed2 = cx.new(Editor::new);
    let p = path.to_path_buf();
    ed2.update(cx, |e, cx| {
        e.mark_config_loaded(cx);
        e.open_grid("data.csv".into(), p.clone(), std::fs::read(&p).unwrap(), cx);
    });
    settle(&ed2, cx);
    let reopened: Vec<usize> = ed2.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().view.cols.hidden().collect()
    });
    assert_eq!(reopened, vec![1], "sidecar still has the pre-delete layout");
}
// ---------------------------------------------------------------------------
// Audit: file lifecycle
// ---------------------------------------------------------------------------

fn regression_big(path: &std::path::Path) -> (PathBuf, String) {
    let big = path.with_file_name("big.csv");
    let mut s = String::from("id,text\n");
    let mut i = 0;
    while s.len() < 3 * 1024 * 1024 {
        s.push_str(&format!("{i},some longish filler text for row {i}\n"));
        i += 1;
    }
    std::fs::write(&big, &s).unwrap();
    (big, s)
}

#[gpui::test]
fn regression_wq_during_background_load_truncates(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let (big, s) = regression_big(&path);
    ed.update(cx, |e, cx| {
        e.open_grid("big.csv".into(), big.clone(), s.clone().into_bytes(), cx);
        assert!(e.active.grid.as_ref().unwrap().loading.is_some());
        // `:wq` / `:x` take this synchronous path.
        e.save_active_sync(true, cx);
    });
    settle(&ed, cx);
    let after = std::fs::read_to_string(&big).unwrap();
    assert_eq!(
        after.lines().count(),
        s.lines().count(),
        ":wq mid-load truncated the file to {} lines",
        after.lines().count()
    );
}

#[gpui::test]
fn editing_waits_for_the_background_load(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let (big, s) = regression_big(&path);
    ed.update(cx, |e, cx| {
        e.open_grid("big.csv".into(), big.clone(), s.clone().into_bytes(), cx);
        assert!(e.active.grid.as_ref().unwrap().loading.is_some());
        // RET / F2 is refused like typing: the prefix is replaced when the
        // load lands, and an edit made to it would be lost.
        e.grid_goto_address("B2", cx);
        e.grid_command(sheets::grid::cmd::GridCmd::EditEnd, cx);
        assert!(e.active.grid.as_ref().unwrap().view.edit.is_none());
        assert!(e.status.contains("Still loading"), "{}", e.status);
        assert!(!e.active.modified);
    });
}

#[gpui::test]
fn regression_quit_save_after_edit_during_load_truncates(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let (big, s) = regression_big(&path);
    ed.update(cx, |e, cx| {
        e.open_grid("big.csv".into(), big.clone(), s.clone().into_bytes(), cx);
        e.grid_command(sheets::grid::cmd::GridCmd::EditEnd, cx);
        e.grid_edit_input("X", cx);
        e.grid_commit_edit(0, 0, cx);
        // C-x C-c → "yes" (and `:wqa`).
        e.save_all_modified(true, cx);
    });
    settle(&ed, cx);
    let after = std::fs::read_to_string(&big).unwrap();
    assert_eq!(
        after.lines().count(),
        s.lines().count(),
        "quit-save mid-load truncated the file to {} lines",
        after.lines().count()
    );
}

fn regression_wait_for(
    ed: &Entity<Editor>,
    cx: &mut TestAppContext,
    mut f: impl FnMut(&Editor) -> bool,
    secs: u64,
) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < until {
        settle(ed, cx);
        if ed.read_with(cx, |e, _| f(e)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

#[gpui::test]
fn regression_save_as_xlsx_strands_an_in_flight_scheme_call(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(define-grid-function (SLOW x) (begin (time/sleep-ms 250) 42))",
    );
    scheme(&ed, cx, "(grid-set-cells (list (list 1 3 \"=SLOW(1)\")))");
    // The call is still running on the grid-function thread.
    assert_ne!(cell(&ed, cx, 1, 3), "42", "call finished too fast to test");
    let xlsx = path.with_extension("xlsx");
    ed.update(cx, |e, cx| e.grid_save_as_xlsx(&xlsx.to_string_lossy(), cx));
    let done = regression_wait_for(
        &ed,
        cx,
        |e| e.active.grid.as_ref().unwrap().cell(1, 3) == "42",
        20,
    );
    let shown = cell(&ed, cx, 1, 3);
    assert!(
        done,
        "SLOW(1) never resolved after Save As renamed the buffer: D2 = {shown:?}"
    );
}

#[gpui::test]
fn regression_control_slow_call_resolves_without_save_as(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(define-grid-function (SLOW x) (begin (time/sleep-ms 250) 42))",
    );
    scheme(&ed, cx, "(grid-set-cells (list (list 1 3 \"=SLOW(1)\")))");
    assert_ne!(cell(&ed, cx, 1, 3), "42");
    let done = regression_wait_for(
        &ed,
        cx,
        |e| e.active.grid.as_ref().unwrap().cell(1, 3) == "42",
        20,
    );
    assert!(done, "control: {:?}", cell(&ed, cx, 1, 3));
}

#[gpui::test]
fn regression_sheet_buffer_goes_stale_when_the_workbook_changes_on_disk(cx: &mut TestAppContext) {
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
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    assert_eq!(cell(&ed, cx, 0, 0), "two");
    // Another app rewrites the workbook: "one" → "ONE", "two" → "TWO".
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/crates/sheets/src/xlsx/testdata/pkg/multi_changed.xlsx"
        ),
        &book,
    )
    .unwrap();
    ed.update(cx, |e, cx| e.auto_revert_file(&b, cx));
    settle(&ed, cx);
    let first = ed.read_with(cx, |e, _| {
        let d = e.inactive.iter().find(|d| d.name == "multi.xlsx").unwrap();
        d.grid.as_ref().unwrap().cell(0, 0).to_string()
    });
    assert_eq!(first, "ONE", "the file's own buffer reverted");
    // Neither buffer is modified, yet the open sheet still shows the old file.
    assert_eq!(
        cell(&ed, cx, 0, 0),
        "TWO",
        "sheet buffer multi.xlsx<Second> kept the old file's contents"
    );
}

#[gpui::test]
fn regression_quit_save_yes_discards_edited_sheet_buffer(cx: &mut TestAppContext) {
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
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    scheme(&ed, cx, "(grid-set-cell 1 0 \"important\")");
    assert!(ed.read_with(cx, |e, _| e.active.modified));
    assert!(ed.read_with(cx, |e, _| e.any_modified()), "quit prompts");
    // C-x C-c → "yes": quit proceeds when this returns true.
    let ok = ed.update(cx, |e, cx| e.save_all_modified(true, cx));
    let still = ed.read_with(cx, |e, _| e.active.modified);
    assert!(
        !(ok && still),
        "quit-save reported success with the edited sheet buffer unsaved (would be discarded)"
    );
}

#[gpui::test]
fn regression_before_save_hook_switching_buffers_writes_wrong_grid(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let other = path.with_file_name("other.csv");
    std::fs::write(&other, "x,y\n1,2\n").unwrap();
    let o = other.clone();
    ed.update(cx, |e, cx| {
        e.open_grid(
            "other.csv".into(),
            o.clone(),
            std::fs::read(&o).unwrap(),
            cx,
        );
    });
    settle(&ed, cx);
    scheme(&ed, cx, "(grid-set-cell 1 1 \"3\")");
    scheme(
        &ed,
        cx,
        "(begin (define (audit-peek) (switch-to-buffer \"data.csv\"))
                (add-hook \"before-save-hook\" \"audit-peek\"))",
    );
    save(&ed, cx);
    let on_disk = std::fs::read_to_string(&other).unwrap();
    assert_eq!(
        on_disk, "x,y\n1,3\n",
        "other.csv got another buffer's contents"
    );
}

fn regression_formula_book(n: usize) -> Vec<u8> {
    let mut cells = Vec::new();
    for i in 0..n {
        cells.push((i, 0, sheets::xlsx::XValue::Number(i as f64), None));
        cells.push((
            i,
            1,
            sheets::xlsx::XValue::Number(0.0),
            Some(format!("A{}*2", i + 1)),
        ));
    }
    sheets::xlsx::write(
        "Data",
        cells.iter().map(|(r, c, v, f)| sheets::xlsx::WriteCell {
            row: *r,
            col: *c,
            value: v,
            formula: f.as_deref(),
            array: None,
            style: None,
        }),
        false,
    )
}

#[gpui::test]
fn two_big_workbooks_opened_together_both_finish_recalculating(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    let n = 150_000;
    let bytes = regression_formula_book(n);
    let a = path.with_file_name("a.xlsx");
    let b = path.with_file_name("b.xlsx");
    std::fs::write(&a, &bytes).unwrap();
    std::fs::write(&b, &bytes).unwrap();
    // Two files dropped at once: both open before the first finishes.
    ed.update(cx, |e, cx| {
        e.open_grid("a.xlsx".into(), a.clone(), bytes.clone(), cx);
        e.open_grid("b.xlsx".into(), b.clone(), bytes.clone(), cx);
        assert!(
            e.active.grid.as_ref().unwrap().formulas.busy(),
            "recalc fit in one slice; raise n"
        );
    });
    // The recalculation loop runs on timers: advance the test clock.
    for _ in 0..400 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(5));
        cx.run_until_parked();
    }
    ed.read_with(cx, |e, _| {
        let a = e.inactive.iter().find(|d| d.name == "a.xlsx").unwrap();
        assert!(
            !a.grid.as_ref().unwrap().formulas.busy(),
            "a.xlsx unfinished"
        );
    });
    let (busy, last) = ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let wrong = (0..n)
            .filter(|&i| g.cell(i, 1) != (2 * i).to_string())
            .count();
        (
            g.formulas.busy(),
            format!("{} wrong cells; last {}", wrong, g.cell(n - 1, 1)),
        )
    });
    assert!(
        !busy,
        "b.xlsx still mid-recalc with no loop driving it; B{n} shows {last:?}"
    );
}

#[gpui::test]
fn regression_sheet_opened_after_an_edit_reads_the_file_not_the_edit(cx: &mut TestAppContext) {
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
    // Edit First before any other sheet is open.
    scheme(&ed, cx, "(grid-set-cell 0 0 \"uno\")");
    scheme(&ed, cx, "(grid-open-sheet \"Second\")");
    scheme(&ed, cx, "(grid-set-cells (list (list 0 1 \"=First!A1\")))");
    assert_eq!(
        cell(&ed, cx, 0, 1),
        "uno",
        "Second's =First!A1 reads the file's value, not First's unsaved edit"
    );
}

#[gpui::test]
fn regression_revert_to_unreadable_xlsx_claims_success(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "a\n1\n", false);
    let x = path.with_extension("xlsx");
    let cells = [(0, 0, sheets::xlsx::XValue::Text("n".into()), None::<&str>)];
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
        e.open_grid("data.xlsx".into(), x.clone(), bytes, cx)
    });
    settle(&ed, cx);
    scheme(&ed, cx, "(grid-set-cell 0 0 \"mine\")");
    // The file is replaced by something unreadable (half-written, …).
    std::fs::write(&x, b"PK\x03\x04garbage").unwrap();
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::RevertBuffer, cx));
    settle(&ed, cx);
    let (status, shown, hist) = ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        (e.status.to_string(), g.cell(0, 0).to_string(), g.hist_len())
    });
    assert!(
        !status.starts_with("Reverted"),
        "revert said {status:?} but the buffer still shows {shown:?} (undo history: {hist} entries)"
    );
}

#[gpui::test]
fn regression_toggle_view_round_trip_drops_formatting(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    keys(&ed, cx, "ctrl-n ctrl-f alt-o b");
    assert!(fmt(&ed, cx, 1, 1).bold);
    keys(&ed, cx, "ctrl-c ctrl-t");
    keys(&ed, cx, "ctrl-c ctrl-t");
    assert!(
        fmt(&ed, cx, 1, 1).bold,
        "bold on B2 lost by grid → text → grid with no edits and no warning"
    );
}

#[gpui::test]
fn regression_write_to_own_path_leaves_buffer_modified(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    scheme(&ed, cx, "(grid-set-cell 1 0 \"kiwi\")");
    let p = path.to_string_lossy().into_owned();
    ed.update(cx, |e, cx| e.write_buffer_to(&p, cx));
    settle(&ed, cx);
    assert!(std::fs::read_to_string(&path).unwrap().contains("kiwi"));
    // Another program then edits the file: auto-revert should pick it up
    // (the buffer equals what's on disk), but it thinks there are unsaved edits.
    std::fs::write(&path, "name,qty,note\nplum,1,\n").unwrap();
    ed.update(cx, |e, cx| e.auto_revert_file(&path, cx));
    settle(&ed, cx);
    let (modified, a2) = ed.read_with(cx, |e, _| {
        (
            e.active.modified,
            e.active.grid.as_ref().unwrap().cell(1, 0).to_string(),
        )
    });
    assert!(
        !modified && a2 == "plum",
        ":w <own file> left modified={modified}, so the outside change was ignored (A2 = {a2:?})"
    );
}

#[gpui::test]
fn regression_write_xlsx_grid_as_csv_writes_a_zip(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "a\n1\n", false);
    let x = path.with_extension("xlsx");
    let cells = [
        (0, 0, sheets::xlsx::XValue::Text("n".into()), None::<&str>),
        (1, 0, sheets::xlsx::XValue::Number(4.0), None),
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
        e.open_grid("data.xlsx".into(), x.clone(), bytes, cx)
    });
    settle(&ed, cx);
    let out = path.with_file_name("export.csv");
    let o = out.to_string_lossy().into_owned();
    // `:w export.csv`
    ed.update(cx, |e, cx| e.write_buffer_to(&o, cx));
    settle(&ed, cx);
    let written = std::fs::read(&out).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&written),
        "n\n4\n",
        "export.csv holds {} bytes starting {:?}",
        written.len(),
        &written[..4.min(written.len())]
    );
}
