use super::*;

#[gpui::test]
fn opens_csv_as_grid_with_header(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().expect("a grid buffer");
        assert_eq!(g.used(), (4, 3));
        assert!(g.wb.header(SHEET), "row 1 detected as header");
        assert_eq!(g.view.frozen_rows, 0, "nothing frozen by default");
        assert_eq!(e.active.special.as_deref(), Some("grid-mode"));
    });
    assert_eq!(cell(&ed, cx, 1, 2), "red, crisp");
}

#[gpui::test]
fn evil_motion_counts_and_edges(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l");
    assert_eq!(cursor(&ed, cx), (1, 1));
    keys(&ed, cx, "shift-g");
    assert_eq!(cursor(&ed, cx), (3, 1), "G = last used row");
    keys(&ed, cx, "2 shift-g");
    assert_eq!(cursor(&ed, cx), (1, 1), "2G = row 2");
    keys(&ed, cx, "$");
    assert_eq!(cursor(&ed, cx), (1, 2));
    keys(&ed, cx, "0 w w w");
    assert_eq!(cursor(&ed, cx), (2, 0), "w wraps to the next row");
    keys(&ed, cx, "}");
    assert_eq!(cursor(&ed, cx), (3, 0), "edge jump stops at the data's end");
    // Infinite scroll: the cursor goes past the data freely.
    keys(&ed, cx, "5 0 0 0 shift-g");
    assert_eq!(cursor(&ed, cx), (4999, 0));
}

#[gpui::test]
fn edit_commit_and_save_changes_one_record(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    // Row 3 (pear), column B: replace 007 with 8.
    keys(&ed, cx, "j j l c 8 escape");
    assert_eq!(cell(&ed, cx, 2, 1), "8");
    ed.read_with(cx, |e, _| assert!(e.active.modified, "edit marks modified"));
    save(&ed, cx);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        disk,
        "name,qty,note\napple,3,\"red, crisp\"\npear,8,\nfig,12,ok\n"
    );
    ed.read_with(cx, |e, _| {
        assert!(!e.active.modified, "saved clears modified")
    });
}

#[gpui::test]
fn save_while_editing_commits_the_pending_edit(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, "j a");
    keys(&ed, cx, "s");
    save(&ed, cx);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert!(disk.contains("\napples,3,"), "pending edit saved: {disk}");
    ed.read_with(cx, |e, _| assert!(!e.grid_editing()));
}

#[gpui::test]
fn untouched_and_visited_empty_space_saves_identically(cx: &mut TestAppContext) {
    let quirky = "a;b\r\n\"x\"\"y\";2\r\n;\r\nlast;row";
    let (ed, path) = setup(cx, quirky, true);
    // Wander far past the data, type a value, then clear it again.
    keys(&ed, cx, "5 0 0 0 shift-g c z escape x");
    save(&ed, cx);
    assert_eq!(std::fs::read(&path).unwrap(), quirky.as_bytes());
}

#[gpui::test]
fn values_are_written_exactly_as_typed(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, "a\n1\n", true);
    keys(&ed, cx, "j c 0 0 7 escape o c 1 e 5 escape");
    keys(
        &ed,
        cx,
        "o c 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 escape",
    );
    save(&ed, cx);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(disk, "a\n007\n1e5\n12345678901234567890\n");
}

#[gpui::test]
fn enter_and_tab_commit_and_move(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j c X tab");
    assert_eq!(cell(&ed, cx, 1, 0), "X");
    assert_eq!(cursor(&ed, cx), (1, 1));
    ed.read_with(cx, |e, _| assert!(!e.grid_editing()));
    keys(&ed, cx, "c Y enter");
    assert_eq!(cell(&ed, cx, 1, 1), "Y");
    assert_eq!(cursor(&ed, cx), (2, 1));
    // C-g cancels.
    keys(&ed, cx, "c Z ctrl-g");
    assert_eq!(cell(&ed, cx, 2, 1), "007");
}

#[gpui::test]
fn structure_ops_and_undo(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j d d");
    assert_eq!(cell(&ed, cx, 1, 0), "pear");
    keys(&ed, cx, "u");
    assert_eq!(cell(&ed, cx, 1, 0), "apple");
    keys(&ed, cx, "ctrl-r");
    assert_eq!(cell(&ed, cx, 1, 0), "pear");
    keys(&ed, cx, "u o");
    assert_eq!(cell(&ed, cx, 2, 0), "");
    assert_eq!(cell(&ed, cx, 3, 0), "pear");
    keys(&ed, cx, "u");
    // Sort by qty descending, header stays put.
    keys(&ed, cx, "l g shift-s");
    assert_eq!(cell(&ed, cx, 0, 0), "name");
    assert_eq!(cell(&ed, cx, 1, 0), "fig");
    // Undo back to the saved point clears modified.
    keys(&ed, cx, "u");
    ed.read_with(cx, |e, _| assert!(!e.active.modified));
}

#[gpui::test]
fn resize_widen_autofit_and_undo(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    let width = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().view.cols.size(2))
    };
    assert_eq!(width(&ed, cx), sheets::grid::view::DEFAULT_COL_WIDTH);
    keys(&ed, cx, "l l >");
    assert!(width(&ed, cx) > sheets::grid::view::DEFAULT_COL_WIDTH);
    keys(&ed, cx, "u");
    assert_eq!(width(&ed, cx), sheets::grid::view::DEFAULT_COL_WIDTH);
}

#[gpui::test]
fn emacs_typing_replaces_the_cell(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, false);
    keys(&ed, cx, "ctrl-n ctrl-f");
    assert_eq!(cursor(&ed, cx), (1, 1));
    keys(&ed, cx, "4 2 enter");
    assert_eq!(cell(&ed, cx, 1, 1), "42");
    assert_eq!(cursor(&ed, cx), (2, 1));
    // C-x C-s still reaches the global map from a grid.
    keys(&ed, cx, "ctrl-x");
    ed.read_with(cx, |e, _| {
        assert_eq!(e.pending_keys, vec!["ctrl-x".to_string()])
    });
}

#[gpui::test]
fn copy_paste_tsv_block(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j v l y");
    let clip = cx.read_from_clipboard().and_then(|i| i.text()).unwrap();
    assert_eq!(clip, "apple\t3\n");
    keys(&ed, cx, "0 j j j p");
    assert_eq!(cell(&ed, cx, 4, 0), "apple");
    assert_eq!(cell(&ed, cx, 4, 1), "3");
}

#[gpui::test]
fn formula_bar_text_and_range_summary(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.bar_text(), ("B2 · qty".to_string(), "3".to_string()));
    });
    keys(&ed, cx, "v j j");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.bar_text().0, "B2:B4");
        assert_eq!(g.summary, "3 cells · Sum 22 · Avg 7.33 · Min 3 · Max 12");
    });
}

#[gpui::test]
fn goto_address_and_header_toggle(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    ed.update(cx, |e, cx| e.grid_goto_address("c4", cx));
    assert_eq!(cursor(&ed, cx), (3, 2));
    keys(&ed, cx, "g h");
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert!(!g.wb.header(SHEET));
    });
}

#[gpui::test]
fn freeze_is_opt_in_and_toggles(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    let frozen = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().view.frozen_rows)
    };
    assert_eq!(frozen(&ed, cx), 0);
    keys(&ed, cx, "g f");
    assert_eq!(frozen(&ed, cx), 1, "cursor on row 1 freezes row 1");
    keys(&ed, cx, "g f j j g f");
    assert_eq!(frozen(&ed, cx), 2, "freezes the rows above the cursor");
    keys(&ed, cx, "g f");
    assert_eq!(frozen(&ed, cx), 0);
}

fn frozen_panes(ed: &Entity<Editor>, cx: &mut TestAppContext) -> (usize, usize) {
    ed.read_with(cx, |e, _| {
        let v = &e.active.grid.as_ref().unwrap().view;
        (v.frozen_rows, v.frozen_cols)
    })
}

#[gpui::test]
fn freeze_panes_and_first_column_keys(cx: &mut TestAppContext) {
    // Evil (and helix, which shares the vim layer).
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l l g shift-f");
    assert_eq!(frozen_panes(&ed, cx), (1, 2), "rows above, columns left");
    keys(&ed, cx, "g shift-f");
    assert_eq!(frozen_panes(&ed, cx), (0, 0), "again unfreezes both");
    keys(&ed, cx, "z f");
    assert_eq!(frozen_panes(&ed, cx), (0, 1));
    keys(&ed, cx, "z f");
    assert_eq!(frozen_panes(&ed, cx), (0, 0));
    // Emacs.
    let (ed, _f) = setup(cx, CSV, false);
    keys(&ed, cx, "down right ctrl-c alt-z");
    assert_eq!(frozen_panes(&ed, cx), (1, 1));
    keys(&ed, cx, "ctrl-c alt-z ctrl-c z");
    assert_eq!(frozen_panes(&ed, cx), (0, 1));
    // Scheme, clamped to the data's columns.
    scheme(&ed, cx, "(grid-freeze-columns 99)");
    assert_eq!(frozen_panes(&ed, cx), (0, 3));
    assert_eq!(eval(&ed, cx, "(grid-frozen-columns)"), "3");
    scheme(&ed, cx, "(grid-freeze-columns 0)");
    assert_eq!(frozen_panes(&ed, cx), (0, 0));
}

#[gpui::test]
fn frozen_columns_stay_while_scrolling_and_the_cursor_stays_visible(cx: &mut TestAppContext) {
    let header: Vec<String> = (0..60).map(|c| format!("h{c}")).collect();
    let row: Vec<String> = (0..60).map(|c| c.to_string()).collect();
    let csv = format!("{}\n{}\n", header.join(","), row.join(","));
    let (ed, _f) = setup(cx, &csv, true);
    scheme(&ed, cx, "(grid-freeze-columns 2)");
    // Far right: the frozen columns are still at the left edge.
    keys(&ed, cx, "4 0 |");
    let visible = |ed: &Entity<Editor>, cx: &mut TestAppContext| {
        ed.read_with(cx, |e, _| {
            let v = &e.active.grid.as_ref().unwrap().view;
            let (_, c) = v.cursor;
            let (x, w) = (v.col_x(c), v.col_px(c));
            (
                v.col_x(0),
                v.col_x(1),
                x,
                x + w,
                v.frozen_width(),
                v.viewport.0,
            )
        })
    };
    let (a, b, x0, x1, fw, vw) = visible(&ed, cx);
    assert_eq!(cursor(&ed, cx).1, 39);
    assert_eq!((a, b), (0.0, sheets::grid::view::DEFAULT_COL_WIDTH));
    assert!(
        x0 >= fw && x1 <= vw + 1e-6,
        "cursor at {x0}..{x1}, band {fw}"
    );
    // Back left: a column that had scrolled under the frozen ones comes
    // out right of them, not behind them.
    keys(&ed, cx, "3 |");
    let (_, _, x0, _, fw, _) = visible(&ed, cx);
    assert_eq!(cursor(&ed, cx).1, 2);
    assert_eq!(x0, fw, "column C sits just right of the frozen band");
    // Into the frozen columns: no scroll needed, none happens.
    keys(&ed, cx, "4 0 | 1 |");
    let (_, _, x0, _, _, _) = visible(&ed, cx);
    assert_eq!(x0, 0.0);
    let scroll = ed.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().view.scroll_x);
    assert!(scroll > 0.0, "the scrolled columns stay where they were");
}

#[gpui::test]
fn frozen_columns_are_remembered_per_file(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, "j l g shift-f");
    assert_eq!(frozen_panes(&ed, cx), (1, 1));
    let ed2 = cx.new(Editor::new);
    let p = path.to_path_buf();
    ed2.update(cx, |e, cx| {
        e.mark_config_loaded(cx);
        e.open_grid("data.csv".into(), p.clone(), std::fs::read(&p).unwrap(), cx);
    });
    settle(&ed2, cx);
    assert_eq!(frozen_panes(&ed2, cx), (1, 1), "from the sidecar");
}

#[gpui::test]
fn toggle_between_grid_and_raw_text(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    keys(&ed, cx, "j c X escape");
    // Grid → raw text: same buffer and file, the unsaved edit carried over.
    keys(&ed, cx, "g r");
    ed.read_with(cx, |e, _| {
        assert!(e.active.grid.is_none());
        assert_eq!(e.active.name, "data.csv");
        assert_eq!(e.active.path.as_deref(), Some(path.as_path()));
        assert!(e.active.modified);
        assert!(
            e.active
                .buffer
                .full_text()
                .starts_with("name,qty,note\nX,3,")
        );
    });
    // Raw text → grid with the same key, still modified, still edited.
    keys(&ed, cx, "ctrl-c ctrl-t");
    assert_eq!(cell(&ed, cx, 1, 0), "X");
    ed.read_with(cx, |e, _| assert!(e.active.modified));
    save(&ed, cx);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("name,qty,note\nX,3,")
    );
}

#[gpui::test]
fn leader_sequences_pass_through_the_grid(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    let leader_bound = ed.read_with(cx, |e, _| {
        !matches!(
            e.keymap.resolve_leader(None, "space"),
            crate::mode::LeaderMatch::Miss
        )
    });
    if leader_bound {
        keys(&ed, cx, "space");
        ed.read_with(cx, |e, _| {
            assert_eq!(e.pending_keys, vec!["space".to_string()])
        });
    }
}

/// Run Scheme as a dispatched command batch (the path key bindings and
/// `M-x` take), so its commands apply as one batch / undo group.
#[gpui::test]
fn scheme_reads_grid_state(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    keys(&ed, cx, "j l");
    assert_eq!(eval(&ed, cx, "(grid-buffer?)"), "#true");
    assert_eq!(eval(&ed, cx, "(grid-cursor)"), "(1 1)");
    assert_eq!(eval(&ed, cx, "(grid-dimensions)"), "(4 3)");
    assert_eq!(eval(&ed, cx, "(grid-current-value)"), "\"3\"");
    assert_eq!(
        eval(&ed, cx, "(grid-header-names)"),
        "(\"name\" \"qty\" \"note\")"
    );
    assert_eq!(eval(&ed, cx, "(grid-column-type \"B\")"), "\"int\"");
    keys(&ed, cx, "v j");
    assert_eq!(eval(&ed, cx, "(grid-selection)"), "(1 1 2 1)");
}

#[gpui::test]
fn scheme_edits_undo_as_one_step(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(begin (grid-set-cell 1 \"A\" \"APPLE\") (grid-set-cells (list (list 2 0 \"PEAR\") (list 3 0 \"FIG\"))) (grid-insert-rows 4 1) (grid-set-cell 4 0 \"kiwi\"))",
    );
    assert_eq!(cell(&ed, cx, 1, 0), "APPLE");
    assert_eq!(cell(&ed, cx, 3, 0), "FIG");
    assert_eq!(cell(&ed, cx, 4, 0), "kiwi");
    keys(&ed, cx, "u");
    assert_eq!(cell(&ed, cx, 1, 0), "apple", "one u undoes the whole batch");
    assert_eq!(cell(&ed, cx, 3, 0), "fig");
    assert_eq!(cell(&ed, cx, 4, 0), "");
    ed.read_with(cx, |e, _| assert!(!e.active.modified));
    // Sort, view and structure calls.
    scheme(
        &ed,
        cx,
        "(begin (grid-sort 1 #t) (grid-move-to 3 \"C\") (grid-freeze-rows 1) (grid-set-zoom 150) (grid-set-column-width 0 120))",
    );
    assert_eq!(cell(&ed, cx, 1, 0), "fig");
    assert_eq!(cursor(&ed, cx), (3, 2));
    ed.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        assert_eq!(g.view.frozen_rows, 1);
        assert!((g.view.zoom - 1.5).abs() < 1e-6);
        assert_eq!(g.view.cols.size(0), 120.0);
    });
}

#[gpui::test]
fn cell_changed_and_load_hooks(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    // The hook records what it saw in a global, read back below.
    scheme(
        &ed,
        cx,
        "(begin (define *seen* '()) (define (on-change cs) (set! *seen* cs)) (add-hook \"grid-cell-changed-hook\" \"on-change\"))",
    );
    keys(&ed, cx, "j c Z escape");
    assert_eq!(eval(&ed, cx, "*seen*"), "((1 0 \"apple\" \"Z\"))");
    // Scheme's own writes don't fire it (no feedback loops).
    scheme(
        &ed,
        cx,
        "(begin (set! *seen* 'none) (grid-set-cell 2 0 \"x\"))",
    );
    assert_eq!(eval(&ed, cx, "*seen*"), "none");
}

#[gpui::test]
fn read_range_calls_back_with_rows(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(begin (define *got* #f) (define (got rows) (set! *got* rows)) (grid-read-range \"A2:B3\" 'got))",
    );
    assert_eq!(
        eval(&ed, cx, "*got*"),
        "((\"apple\" \"3\") (\"pear\" \"007\"))"
    );
}

#[gpui::test]
fn styling_rules_formats_and_errors(cx: &mut TestAppContext) {
    let (ed, path) = setup(cx, CSV, true);
    scheme(
        &ed,
        cx,
        "(begin (grid-format-column \"B\" \"#,##0.00\") (grid-highlight-rule \"B\" \">\" 10 'error) (grid-column-face 0 'keyword))",
    );
    ed.read_with(cx, |e, _| {
        let s = &e.active.grid.as_ref().unwrap().style;
        assert_eq!(s.display(1, "12").as_deref(), Some("12.00"));
        assert_eq!(s.face(0, 1, "12", |_| ""), Some("error"));
        assert_eq!(s.face(0, 1, "3", |_| ""), None);
        assert_eq!(s.face(0, 0, "apple", |_| ""), Some("keyword"));
    });
    // Display-only: the file is unchanged on save.
    save(&ed, cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), CSV);
    scheme(&ed, cx, "(grid-format-column \"B\" \"nope\")");
    ed.read_with(cx, |e, _| {
        assert!(e.status.contains("not a number format"), "{}", e.status)
    });
    scheme(&ed, cx, "(grid-clear-styles)");
    ed.read_with(cx, |e, _| {
        assert!(!e.active.grid.as_ref().unwrap().style.touches(1));
    });
}

#[gpui::test]
fn load_hook_styles_matching_files(cx: &mut TestAppContext) {
    test_context(cx);
    let dir = std::env::temp_dir().join(format!("macros-grid-hook-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sales.csv");
    std::fs::write(&path, CSV).unwrap();
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        for src in crate::runtime::startup_scripts() {
            e.run_script_blocking(src, cx);
        }
        // The documented example from scheme/grid.scm.
        e.run_script_blocking(
            "(define (my-sales-grid name)
               (when (string-contains? name \"sales\")
                 (grid-format-column \"B\" \"$#,##0.00\")
                 (grid-highlight-rule \"B\" \">\" 10 'warning)))
             (add-hook \"grid-load-hook\" \"my-sales-grid\")",
            cx,
        );
        e.mark_config_loaded(cx);
        e.open_grid(
            "sales.csv".into(),
            path.clone(),
            std::fs::read(&path).unwrap(),
            cx,
        );
    });
    settle(&ed, cx);
    ed.read_with(cx, |e, _| {
        let s = &e.active.grid.as_ref().unwrap().style;
        assert_eq!(s.display(1, "12").as_deref(), Some("$12.00"));
        assert_eq!(s.face(0, 1, "12", |_| ""), Some("warning"));
    });
}
