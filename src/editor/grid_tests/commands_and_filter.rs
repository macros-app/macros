use super::*;

#[gpui::test]
fn kill_ring_paste_yank_pop_and_quoted_round_trip(cx: &mut TestAppContext) {
    let tricky = "a,b\n\"say \"\"hi\"\"\",\"two\nlines\"\nx,y\n";
    let (ed, path) = setup(cx, tricky, false);
    // Copy the two tricky cells, paste them at B3, and they survive.
    keys(&ed, cx, "down shift-right alt-w down");
    keys(&ed, cx, "ctrl-y");
    assert_eq!(cell(&ed, cx, 2, 1), "say \"hi\"");
    assert_eq!(cell(&ed, cx, 2, 2), "two\nlines");
    // An outside copy joins the kill ring; M-y swaps the paste for the older kill.
    keys(&ed, cx, "escape ctrl-home");
    clipboard(&ed, cx, "outside");
    keys(&ed, cx, "ctrl-y");
    assert_eq!(cell(&ed, cx, 0, 0), "outside");
    keys(&ed, cx, "alt-y");
    assert_eq!(cell(&ed, cx, 0, 0), "say \"hi\"", "M-y: the previous kill");
    assert_eq!(cell(&ed, cx, 0, 1), "two\nlines");
    keys(&ed, cx, "ctrl-/");
    assert_eq!(
        cell(&ed, cx, 0, 0),
        "a",
        "one undo removes the yank-popped paste"
    );
    keys(&ed, cx, "alt-y");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("not a yank"), "{}", e.status)
    });
    // CSV text from a text buffer pastes into columns.
    clipboard(&ed, cx, "p,q\n1,2\n");
    keys(&ed, cx, "ctrl-y");
    assert_eq!(
        (cell(&ed, cx, 0, 1), cell(&ed, cx, 1, 1)),
        ("q".into(), "2".into())
    );
    keys(&ed, cx, "ctrl-/ ctrl-/");
    save(&ed, cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), tricky);
}

#[gpui::test]
fn org_style_row_and_column_moves_stay_byte_exact(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    keys(&ed, cx, "down alt-down");
    assert_eq!(cell(&ed, cx, 2, 0), "apple");
    assert_eq!(cursor(&ed, cx), (2, 0), "the cursor follows the row");
    keys(&ed, cx, "alt-up alt-up");
    assert_eq!(cell(&ed, cx, 1, 0), "apple", "the header row stays put");
    save(&ed, cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CSV);
    // Columns, with undo.
    keys(&ed, cx, "alt-right");
    assert_eq!(cell(&ed, cx, 0, 1), "name");
    assert_eq!(cursor(&ed, cx).1, 1);
    keys(&ed, cx, "ctrl-/");
    save(&ed, cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CSV);
}

#[gpui::test]
fn copy_down_series_fill_and_prefix_flag(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    // S-RET on 5 (above it 1): the next value steps by 4, cursor follows.
    keys(&ed, cx, "down down right shift-enter");
    assert_eq!(cell(&ed, cx, 3, 1), "9");
    assert_eq!(cursor(&ed, cx), (3, 1));
    // C-u S-RET copies plainly.
    keys(&ed, cx, "ctrl-u shift-enter");
    assert_eq!(cell(&ed, cx, 4, 1), "9");
    // Fill a selection from its first two values: Mon, Tue → Wed, Thu, Fri.
    scheme(&ed, cx, "(grid-select-range 1 2 5 2)");
    scheme(
        &ed,
        cx,
        "(grid-set-cells (list (list 3 2 \"\") (list 4 2 \"\") (list 5 2 \"\")))",
    );
    scheme(&ed, cx, "(grid-select-range 1 2 5 2)");
    keys(&ed, cx, "shift-enter");
    assert_eq!(cell(&ed, cx, 5, 2), "Fri");
    // C-u C-d clears the whole row.
    keys(&ed, cx, "escape ctrl-home down ctrl-u ctrl-d");
    assert_eq!(
        (cell(&ed, cx, 1, 0), cell(&ed, cx, 1, 2)),
        (String::new(), String::new())
    );
}

#[gpui::test]
fn emacs_habits_case_kill_exchange_and_sort_prompt(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    keys(&ed, cx, "down alt-u");
    assert_eq!(cell(&ed, cx, 1, 0), "APPLE");
    keys(&ed, cx, "alt-c");
    assert_eq!(cell(&ed, cx, 1, 0), "Apple");
    // C-k kills to the end of the row, onto the kill ring.
    keys(&ed, cx, "right ctrl-k");
    assert_eq!(
        (cell(&ed, cx, 1, 1), cell(&ed, cx, 1, 2)),
        (String::new(), String::new())
    );
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.kill_ring.last().map(String::as_str),
            Some("3\tred, crisp\n")
        )
    });
    // C-x C-x swaps the cursor and the anchor.
    keys(&ed, cx, "ctrl-space down down ctrl-x ctrl-x");
    assert_eq!(cursor(&ed, cx), (1, 1));
    keys(&ed, cx, "ctrl-g");
    // `C-u C-c C-s` asks how to sort; N = numeric, descending.
    keys(&ed, cx, "ctrl-u ctrl-c ctrl-s");
    keys(&ed, cx, "N");
    assert_eq!(cell(&ed, cx, 1, 0), "fig", "12 sorts first, descending");
    // C-x h selects everything.
    keys(&ed, cx, "ctrl-x h");
    assert_eq!(eval(&ed, cx, "(grid-selection)"), "(0 0 3 2)");
}

#[gpui::test]
fn filters_narrowing_and_motion_over_hidden_rows(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, true);
    keys(&ed, cx, "l g /");
    submit(&ed, cx, ">2");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert!(
            !g.row_shown(1) && g.row_shown(2) && g.row_shown(0),
            "header pinned"
        );
        assert_eq!(g.filter_status(), "B>2 · 3/4 rows");
    });
    // j steps over hidden rows; the cursor never sits on one.
    keys(&ed, cx, "g g j");
    assert_eq!(cursor(&ed, cx), (2, 1));
    // Stacking a second filter, then copying copies only what's shown.
    scheme(&ed, cx, "(grid-filter-rows \"C\" \"matches\" \"^T\")");
    assert_eq!(eval(&ed, cx, "(grid-visible-row-count)"), "3");
    assert_eq!(eval(&ed, cx, "(grid-row-visible? 3)"), "#f");
    keys(&ed, cx, "shift-v shift-g y");
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.kill_ring.last().map(String::as_str),
            Some("b\t5\tTue\nd\t8\tThu\n")
        )
    });
    // Deleting rows under a filter removes only the shown ones.
    keys(&ed, cx, "escape g g j shift-v j d d");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.grid.as_ref().unwrap().used(), (3, 3))
    });
    assert_eq!(cell(&ed, cx, 1, 0), "a");
    assert_eq!(cell(&ed, cx, 2, 0), "c");
    keys(&ed, cx, "u");
    assert_eq!(cell(&ed, cx, 4, 0), "d", "one undo restores both rows");
    // Widen, then narrow to a selection.
    keys(&ed, cx, "z w");
    ed.read_with(cx, |e, _| {
        assert!(e.active.grid.as_ref().unwrap().filters.is_empty())
    });
    keys(&ed, cx, "g g j j shift-v j z n");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.filter_status(), "rows 3–4 · 2/4 rows");
    });
    // Filter by the cursor's value.
    keys(&ed, cx, "z w g g j l g *");
    ed.read_with(cx, |e, _| {
        assert_eq!(
            e.active.grid.as_ref().unwrap().filter_status(),
            "B=1 · 1/4 rows"
        )
    });
}

#[gpui::test]
fn synchronous_reads_and_map_cells(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, true);
    assert_eq!(eval(&ed, cx, "(grid-cell 2 \"C\")"), "\"Tue\"");
    assert_eq!(
        eval(&ed, cx, "(grid-column-values 'B)"),
        "(\"1\" \"5\" \"3\" \"8\")"
    );
    assert_eq!(
        eval(&ed, cx, "(grid-row-values 1)"),
        "(\"a\" \"1\" \"Mon\")"
    );
    // grid-map-cells over a selection, one undo step.
    scheme(&ed, cx, "(grid-select-range 1 2 3 2)");
    scheme(
        &ed,
        cx,
        "(grid-map-cells (lambda (v) (string-append v \"!\")))",
    );
    assert_eq!(cell(&ed, cx, 3, 2), "Wed!");
    keys(&ed, cx, "escape u");
    assert_eq!(cell(&ed, cx, 1, 2), "Mon");
    // Reads see edits made since.
    scheme(&ed, cx, "(grid-set-cell 1 0 \"z\")");
    assert_eq!(eval(&ed, cx, "(grid-cell 1 0)"), "\"z\"");
}

#[gpui::test]
fn extended_styling_api(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, NUMS, true);
    scheme(
        &ed,
        cx,
        "(begin (grid-row-highlight-rule \"C\" \"=\" \"Wed\" 'error)
                (grid-highlight-rule \"B\" \"top\" 2 'success)
                (grid-set-cell-face 1 0 'warning)
                (grid-stripe-rows #t) (grid-header-face 'keyword)
                (grid-column-align \"A\" 'center)
                (grid-set-column-hidden \"C\" #t))",
    );
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        let s = &g.style;
        let row = |r: usize| move |c: usize| g.cell(r, c);
        assert_eq!(s.face(3, 0, "c", row(3)), Some("error"), "row rule");
        assert_eq!(s.face(4, 1, "8", row(4)), Some("success"), "top 2");
        assert_eq!(s.face(2, 1, "5", row(2)), Some("success"));
        assert_eq!(s.face(1, 1, "1", row(1)), None);
        assert_eq!(s.face(1, 0, "a", row(1)), Some("warning"), "cell face");
        assert_eq!(s.stripe.as_deref(), Some("grid-stripe"));
        assert_eq!(s.align(0), Some(sheets::grid::style::Align::Center));
        assert!(!g.view.cols.shown(2));
    });
    // Columnar rules follow edits.
    scheme(&ed, cx, "(grid-set-cell 1 \"B\" \"100\")");
    keys(&ed, cx, "j");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.style.face(1, 1, "100", |_| ""), Some("success"));
        assert_eq!(g.style.face(2, 1, "5", |_| ""), None, "no longer top 2");
    });
    scheme(&ed, cx, "(grid-highlight-rule #f \"top\" 3 'x)");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("needs a column"), "{}", e.status)
    });
    // l skips the hidden column; display-only, so the file is unchanged.
    keys(&ed, cx, "g g l l");
    assert_eq!(cursor(&ed, cx).1, 3, "l skips the hidden column C");
    scheme(&ed, cx, "(grid-set-cell 1 \"B\" \"1\")");
    save(&ed, cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), NUMS);
}

#[gpui::test]
fn completion_column_jump_export_and_mode_line(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "k,status\na,open\nb,done\nc,open\nd,\n", false);
    // Completion offers the column's values, most common first.
    keys(&ed, cx, "ctrl-end ctrl-alt-i");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.completing_candidates, ["open", "done"])
    });
    submit(&ed, cx, "done");
    assert_eq!(cell(&ed, cx, 4, 1), "done");
    // Declared choices win.
    scheme(
        &ed,
        cx,
        "(grid-column-choices \"B\" '(\"open\" \"closed\"))",
    );
    keys(&ed, cx, "ctrl-alt-i");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.completing_candidates, ["open", "closed"])
    });
    keys(&ed, cx, "ctrl-g");
    // Jump to a column by header name.
    keys(&ed, cx, "ctrl-home ctrl-c j");
    submit(&ed, cx, "stat");
    assert_eq!(cursor(&ed, cx), (0, 1));
    // The mode line shows the cursor cell and its column type.
    ed.read_with(cx, |e, _| {
        let line: String = e
            .mode_line_segments()
            .iter()
            .map(|(t, _)| t.to_string())
            .collect();
        assert!(line.contains("B1 · text"), "{line}");
    });
    // Export: the whole sheet as an org table, onto the kill ring.
    keys(&ed, cx, "ctrl-c ctrl-e o");
    ed.read_with(cx, |e, _| {
        let org = e.kill_ring.last().unwrap();
        assert!(org.starts_with("| k | status |\n|---+--------|\n"), "{org}");
    });
}

#[gpui::test]
fn org_table_to_grid_and_mode_hooks(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    scheme(
        &ed,
        cx,
        "(begin (define *hooked* 0) (define (on-grid) (set! *hooked* (+ *hooked* 1)))
                (add-hook \"grid-mode-hook\" \"on-grid\")
                (define *moves* 0) (define (on-move) (set! *moves* (+ *moves* 1)))
                (add-hook \"grid-selection-changed-hook\" \"on-move\"))",
    );
    keys(&ed, cx, "down down");
    assert_eq!(eval(&ed, cx, "*moves*"), "2");
    ed.update(cx, |e, cx| {
        let doc = make_document(
            "notes.org".into(),
            None,
            "intro\n| x | y |\n|---+---|\n| 1 | a\\vert{}b |\n",
        );
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(doc);
        e.move_to(10, cx);
        e.apply_command(
            EditorCommand::Grid(sheets::grid::cmd::GridCmd::OrgTableToGrid.into()),
            cx,
        );
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().expect("a grid from the table");
        assert_eq!(e.active.name, "*table: notes.org*");
        assert!(g.wb.header(SHEET));
        assert_eq!(g.cell(1, 1), "a|b");
        assert!(e.active.modified, "unsaved until written");
    });
    assert_eq!(
        eval(&ed, cx, "*hooked*"),
        "1",
        "grid-mode-hook ran for the new grid"
    );
}

#[gpui::test]
fn grid_options_apply_to_new_grids(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, false);
    scheme(
        &ed,
        cx,
        "(begin (grid-default-column-width 90) (grid-auto-header #f) (grid-max-autofit-width 30))",
    );
    let second = path.with_file_name("second.csv");
    std::fs::write(&second, CSV).unwrap();
    ed.update(cx, |e, cx| {
        let bytes = std::fs::read(&second).unwrap();
        e.open_grid("second.csv".into(), second.clone(), bytes, cx);
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.view.cols.size(5), 90.0);
        assert!(!g.wb.header(SHEET), "auto-header #f forces row 1 to data");
    });
    keys(&ed, cx, "right right ctrl-c =");
    ed.read_with(cx, |e, _| {
        assert!(e.active.grid.as_ref().unwrap().view.cols.size(2) <= 30.0)
    });
}

#[gpui::test]
fn dispatch_menu_opens_from_question_mark(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "?");
    ed.read_with(cx, |e, _| {
        assert!(e.transient.is_some(), "the grid menu is up")
    });
    keys(&ed, cx, "j");
    assert!(
        ed.read_with(cx, |e, _| e.minibuffer.is_some()),
        "j: jump to column"
    );
}

#[gpui::test]
fn colon_opens_ex_and_ex_commands_understand_the_grid(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, ":");
    ed.read_with(cx, |e, _| {
        assert!(
            matches!(
                e.minibuffer.as_ref().map(|m| &m.purpose),
                Some(MinibufferPurpose::ExCommand)
            ),
            "`:` opens the ex prompt in a grid"
        );
    });
    ed.update(cx, |e, _| e.minibuffer = None);
    let ex = |ed: &Entity<Editor>, cx: &mut TestAppContext, line: &str| {
        ed.update(cx, |e, cx| e.run_ex_command(line, cx));
        settle(ed, cx);
    };
    ex(&ed, cx, "3");
    assert_eq!(cursor(&ed, cx), (2, 0), ":3 = row 3");
    ex(&ed, cx, "C2");
    assert_eq!(cursor(&ed, cx), (1, 2), ":C2 jumps to the cell");
    ex(&ed, cx, "$");
    assert_eq!(cursor(&ed, cx), (3, 2), ":$ = last row");
    ex(&ed, cx, "A2:B3");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.active.grid.as_ref().unwrap().bar_text().0, "A2:B3");
    });
    ex(&ed, cx, "g/apple/d");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("not grid cells"), "{}", e.status)
    });
    assert_eq!(
        cell(&ed, cx, 1, 0),
        "apple",
        "line commands don't touch the grid"
    );
    // :w still saves through the grid.
    keys(&ed, cx, "escape c Q escape");
    ex(&ed, cx, "w");
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(std::fs::read_to_string(&path).unwrap().contains("Q"));
}

#[gpui::test]
fn grid_read_only_mode_blocks_mutations_and_survives_view_toggle(cx: &mut TestAppContext) {
    let (ed, _path) = setup(cx, CSV, false);
    assert_eq!(cell(&ed, cx, 1, 0), "apple");

    // Enable read-only mode on the grid buffer.
    scheme(&ed, cx, "(read-only-mode)");
    ed.read_with(cx, |e, _| assert!(e.active.read_only));

    // Navigation still works.
    keys(&ed, cx, "down");
    assert_eq!(cursor(&ed, cx), (1, 0));

    // GridCmd edits (Clear, DeleteRow, EditStart) are refused.
    for cmd in [
        sheets::grid::cmd::GridCmd::Clear,
        sheets::grid::cmd::GridCmd::DeleteRow,
        sheets::grid::cmd::GridCmd::EditStart,
    ] {
        ed.update(cx, |e, cx| e.grid_command(cmd, cx));
        ed.read_with(cx, |e, _| {
            assert_eq!(e.status.as_ref(), "Buffer is read-only");
            assert!(e.active.grid.as_ref().unwrap().view.edit.is_none());
        });
    }

    // Typing over a cell is refused.
    ed.update(cx, |e, cx| {
        assert!(e.grid_type_text("Z", cx));
    });
    ed.read_with(cx, |e, _| {
        assert_eq!(e.status.as_ref(), "Buffer is read-only");
        assert!(e.active.grid.as_ref().unwrap().view.edit.is_none());
    });

    // Scheme GridOp mutations (grid-set-cell, grid-insert-rows, grid-replace-all) are refused.
    scheme(&ed, cx, r#"(grid-set-cell 1 0 "MUTATED")"#);
    scheme(&ed, cx, "(grid-insert-rows 1 1)");
    scheme(
        &ed,
        cx,
        r#"(grid-replace-all "apple" "PEAR" 'literal 'sheet)"#,
    );
    assert_eq!(cell(&ed, cx, 1, 0), "apple");

    // Toggling between grid and raw text view preserves read_only.
    ed.update(cx, |e, cx| e.grid_view_as_text(cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(e.active.grid.is_none());
        assert!(e.active.read_only);
    });
    ed.update(cx, |e, cx| e.grid_mode_from_text(cx));
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        assert!(e.active.grid.is_some());
        assert!(e.active.read_only);
    });
}
