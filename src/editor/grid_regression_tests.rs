//! Grid regression tests covering literal `=` handling, rendering edge cases,
//! filtering, formula entry, and range fill.

use super::test_harness::{
    KeyStyle, TempFile, grid_cell as cell, grid_is_formula as is_formula, grid_keys as keys,
    grid_setup, grid_stored as stored, headless_clear_messages as clear_msgs,
    headless_eval as eval, headless_messages as status, headless_scheme as scheme, headless_settle,
    window_grid,
};
use super::*;
use crate::element::LineX;
use gpui::{Entity, TestAppContext, VisualTestContext};

fn setup(cx: &mut TestAppContext, csv: &str, evil: bool) -> (Entity<Editor>, TempFile) {
    grid_setup(
        cx,
        "grid-audit",
        csv,
        if evil {
            KeyStyle::Evil
        } else {
            KeyStyle::Emacs
        },
    )
}

/// A windowed editor (so prepaint/paint run).
fn setup_window<'a>(
    cx: &'a mut TestAppContext,
    csv: &str,
) -> (Entity<Editor>, &'a mut VisualTestContext, TempFile) {
    window_grid(cx, "grid-audit", csv)
}

fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 6);
}

#[gpui::test]
fn probe_window_draws(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b\n1,2\n");
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let viewport = ed.read_with(vcx, |e, _| e.active.grid.as_ref().unwrap().view.viewport);
    assert!(
        viewport.0 > 0.0 && viewport.1 > 0.0,
        "expected non-empty viewport after draw, got {viewport:?}"
    );
}

// ---- literal "=…" text turns into formulas ---------------------------------

const LIT: &str = "k,v\nx,=foo\ny,=1+1\nz,\n";

#[gpui::test]
fn literal_equals_text_from_csv_is_text(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, LIT, false);
    assert!(!is_formula(&ed, cx, 1, 1));
    assert_eq!(cell(&ed, cx, 2, 1), "=1+1");
}

#[gpui::test]
fn regression_copy_paste_turns_literal_into_formula(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, LIT, false);
    // Copy B3 (literal "=1+1"), paste into B4.
    scheme(&ed, cx, "(grid-move-to 2 1)");
    keys(&ed, cx, "alt-w");
    scheme(&ed, cx, "(grid-move-to 3 1)");
    keys(&ed, cx, "ctrl-y");
    assert!(
        !is_formula(&ed, cx, 3, 1),
        "pasted literal text became a formula: shows {:?}",
        cell(&ed, cx, 3, 1)
    );
}

#[gpui::test]
fn regression_map_cells_turns_literal_into_formula_and_blocks_csv_save(cx: &mut TestAppContext) {
    let (ed, _path) = setup(cx, LIT, false);
    scheme(&ed, cx, "(grid-select-range 1 1 2 1)");
    scheme(&ed, cx, "(grid-trim-cells)");
    ed.update(cx, |e, cx| e.apply_command(EditorCommand::SaveBuffer, cx));
    settle(&ed, cx);
    assert!(
        !is_formula(&ed, cx, 1, 1),
        "trim turned literal '=foo' into a formula: {:?}",
        cell(&ed, cx, 1, 1)
    );
}

#[gpui::test]
fn regression_upcase_turns_literal_into_formula(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, LIT, false);
    scheme(&ed, cx, "(grid-move-to 1 1)");
    keys(&ed, cx, "alt-u");
    assert!(
        !is_formula(&ed, cx, 1, 1),
        "upcase turned literal '=foo' into formula: {:?}",
        cell(&ed, cx, 1, 1)
    );
}

#[gpui::test]
fn regression_editing_literal_turns_into_formula(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, LIT, false);
    scheme(&ed, cx, "(grid-move-to 2 1)");
    keys(&ed, cx, "f2 0 enter");
    assert!(
        !is_formula(&ed, cx, 2, 1),
        "editing literal text made it a formula: {:?}",
        cell(&ed, cx, 2, 1)
    );
}

// ---- grid-set-cells silently drops non-string values ----------------------

#[gpui::test]
fn scheme_writes_numbers_and_reports_bad_values(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,2\n3,4\n", false);
    clear_msgs(&ed, cx);
    scheme(&ed, cx, "(grid-set-cells (list (list 1 0 42)))");
    scheme(&ed, cx, "(grid-select-range 1 0 2 1)");
    scheme(
        &ed,
        cx,
        "(grid-map-cells (lambda (v) (* 2 (string->number v))))",
    );
    // Numbers are written as their text: 42 doubled, 4 doubled.
    assert_eq!(cell(&ed, cx, 1, 0), "84");
    assert_eq!(cell(&ed, cx, 2, 1), "8");
    scheme(&ed, cx, "(grid-set-cells (list (list 1 0 (list 1 2))))");
    assert!(status(&ed, cx).contains("skipped"), "{}", status(&ed, cx));
}

// ---- rendering ---------------------------------------------------------------

use super::grid::element::GridElement;
use super::grid::element::probe::{Probe, Seen};
use gpui::{point, px, size};
use std::{cell::RefCell, rc::Rc};

fn draw(ed: &Entity<Editor>, vcx: &mut VisualTestContext) -> Seen {
    let seen = Rc::new(RefCell::new(Seen::default()));
    for _ in 0..2 {
        let s2 = seen.clone();
        let e2 = ed.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(900.), px(600.)),
            move |_, _| Probe {
                inner: GridElement {
                    editor: e2,
                    pane: 0,
                },
                seen: s2,
            },
        );
        vcx.run_until_parked();
    }
    seen.take()
}

fn vscheme(ed: &Entity<Editor>, vcx: &mut VisualTestContext, src: &str) {
    ed.update(vcx, |e, _| {
        e.publish_point();
        e.script.dispatch(src, false);
    });
    for _ in 0..4 {
        vcx.run_until_parked();
        ed.read_with(vcx, |e, _| {
            let _ = e.script.eval("0");
        });
        vcx.run_until_parked();
    }
}

#[gpui::test]
fn regression_render_right_aligned_text_shows_hashes(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "name,b\nA rather long piece of text here,x\n");
    vscheme(&ed, vcx, "(grid-column-align \"A\" 'right)");
    let s = draw(&ed, vcx);
    let texts: Vec<&String> = s.cells.iter().map(|c| &c.0).collect();
    assert!(
        !texts.iter().any(|t| t.starts_with('#')),
        "right-aligned text drawn as hashes: {texts:?}"
    );
}

#[gpui::test]
fn regression_render_long_text_in_number_column_shows_hashes(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "qty,b\n1,x\n2,x\n3,x\n");
    // Type a note into the int column after the file loaded.
    vscheme(&ed, vcx, "(grid-set-cell 4 0 \"pending, see notes\")");
    let s = draw(&ed, vcx);
    let texts: Vec<&String> = s.cells.iter().map(|c| &c.0).collect();
    assert!(
        !texts.iter().any(|t| t.starts_with('#')),
        "text in a number column drawn as hashes: {texts:?}"
    );
}

#[gpui::test]
fn regression_render_show_formulas_overflow_hides_formula(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(
        cx,
        "a,b\nsome long text that spills over into the next cells,\n",
    );
    vscheme(&ed, vcx, "(grid-set-cell 1 1 \"=\\\"\\\"\")");
    vscheme(&ed, vcx, "(grid-show-formulas)");
    let shows = ed.read_with(vcx, |e, _| {
        e.active.grid.as_ref().unwrap().shown_text(1, 1).to_string()
    });
    let s = draw(&ed, vcx);
    let texts: Vec<&String> = s.cells.iter().map(|c| &c.0).collect();
    assert!(
        texts.iter().any(|t| t.as_str() == shows),
        "B2's formula text {shows:?} is not drawn: A2's overflow covers it"
    );
}

#[gpui::test]
fn regression_render_huge_column_width_panics(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b\nhello,x\n");
    vscheme(&ed, vcx, "(grid-set-column-width 0 1e20)");
    let w = ed.read_with(vcx, |e, _| {
        e.active.grid.as_ref().unwrap().view.cols.size(0)
    });
    assert!(
        w.is_finite() && w > 0.0,
        "column width must stay finite: {w}"
    );
    let s = draw(&ed, vcx);
    assert!(
        !s.cells.is_empty(),
        "grid still draws cells after huge width"
    );
}

#[gpui::test]
fn regression_render_huge_freeze_is_slow(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b\nhello,x\n");
    vscheme(&ed, vcx, "(grid-freeze-rows 20000000)");
    let t = std::time::Instant::now();
    let _ = draw(&ed, vcx);
    let el = t.elapsed();
    assert!(
        el < std::time::Duration::from_millis(200),
        "frame took {el:?}"
    );
}

#[gpui::test]
fn regression_render_completion_popup_rows_at_low_zoom(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b\n1,2\n");
    vscheme(&ed, vcx, "(grid-set-zoom 10)");
    vscheme(&ed, vcx, "(grid-move-to 3 3)");
    ed.update(vcx, |e, cx| {
        for k in ["=", "s", "u"] {
            let ks = super::ex::token_keystroke(k).unwrap();
            e.dispatch_keystroke(&ks, cx);
        }
    });
    vcx.run_until_parked();
    assert!(ed.read_with(vcx, |e, _| e.grid_completion_open()));
    let s = draw(&ed, vcx);
    assert!(
        s.popup_row_height.unwrap_or(99.0) >= 10.0,
        "popup rows {:?} px tall",
        s.popup_row_height
    );
}

#[gpui::test]
fn regression_render_selection_outline_over_frozen_rows(cx: &mut TestAppContext) {
    let csv: String = (0..200).map(|i| format!("r{i},{i}\n")).collect();
    let (ed, vcx, _f) = setup_window(cx, &csv);
    vscheme(&ed, vcx, "(grid-freeze-rows 3)");
    vscheme(&ed, vcx, "(grid-move-to 150 0)");
    let _ = draw(&ed, vcx);
    vscheme(&ed, vcx, "(grid-select-range 10 0 160 1)");
    let s = draw(&ed, vcx);
    let top = s.outlines.iter().map(|q| q.1).fold(f32::INFINITY, f32::min);
    assert!(
        top >= s.frozen_bottom - 2.0,
        "selection outline drawn over the frozen rows (top {top} < {})",
        s.frozen_bottom
    );
}

#[gpui::test]
fn render_frozen_columns_stay_left_and_clip_the_scrolled_ones(cx: &mut TestAppContext) {
    let header: Vec<String> = (0..60).map(|c| format!("h{c}")).collect();
    let csv = format!("{}\n", header.join(","));
    let (ed, vcx, _f) = setup_window(cx, &csv);
    vscheme(&ed, vcx, "(grid-freeze-columns 1)");
    vscheme(&ed, vcx, "(grid-move-to 0 40)");
    let s = draw(&ed, vcx);
    let h0 = s.cells.iter().find(|c| c.0 == "h0").expect("A1 drawn");
    assert!(
        (h0.3 + h0.4 - s.frozen_right).abs() < 1.0,
        "column A stays at the left edge: {h0:?}"
    );
    // Scrolled: B is under A now, and later columns follow it.
    assert!(
        !s.cells.iter().any(|c| c.0 == "h1"),
        "column B scrolled away"
    );
    assert!(s.cells.iter().any(|c| c.0 == "h20"));
    // Only columns at least partly right of the frozen one are drawn.
    for c in s.cells.iter().filter(|c| c.0 != "h0") {
        assert!(c.3 + c.4 > s.frozen_right, "{c:?} under the frozen column");
    }
    // A1 isn't rendered twice (once frozen, once scrolled).
    assert_eq!(s.cells.iter().filter(|c| c.0 == "h0").count(), 1);
}

#[gpui::test]
fn regression_render_enormous_column_width_overflows(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b\nhello,x\n");
    vscheme(&ed, vcx, "(grid-set-column-width 0 1e30)");
    let s = draw(&ed, vcx);
    assert!(
        !s.cells.is_empty(),
        "grid still draws cells after 1e30 width"
    );
}

#[gpui::test]
fn regression_formula_bar_click_caret(cx: &mut TestAppContext) {
    let text: String = "abcdefghij".repeat(6);
    let (ed, vcx, _f) = setup_window(cx, &format!("{text},b\n1,2\n"));
    let _ = draw(&ed, vcx);
    let chrome_w = vcx.update(|window, cx| {
        let s = cx.global::<crate::settings::Settings>();
        let size = px(s.font_size().min(14.0) * 0.92);
        let f = gpui::font(s.font_family().to_string());
        let run = gpui::TextRun {
            len: 1,
            font: f,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
            letter_spacing: None,
        };
        f32::from(
            window
                .text_system()
                .shape_line("0".into(), size, &[run])
                .x_for_index(1),
        )
    });
    let geo = ed.read_with(vcx, |e, _| *e.grid_ui.geom.get(&0).unwrap());
    let (ox, oy) = (f32::from(geo.origin.x), f32::from(geo.origin.y));
    let x = ox + 200.0 + 34.0 + 40.0 * chrome_w + 0.3 * chrome_w;
    ed.update(vcx, |e, cx| {
        assert!(e.grid_mouse_down(
            point(px(x), px(oy + 12.)),
            gpui::MouseButton::Left,
            1,
            false,
            cx
        ));
    });
    let caret = ed.read_with(vcx, |e, _| {
        e.active
            .grid
            .as_ref()
            .unwrap()
            .view
            .edit
            .as_ref()
            .map(|e| e.caret)
    });
    assert_eq!(caret, Some(40));
}

#[gpui::test]
fn regression_header_click_left_edge_after_hidden_col_collapses(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b,c\n1,2,3\n");
    vscheme(&ed, vcx, "(grid-set-column-hidden 0 #t)");
    let _ = draw(&ed, vcx);
    let geo = ed.read_with(vcx, |e, _| *e.grid_ui.geom.get(&0).unwrap());
    let (ox, oy) = (f32::from(geo.origin.x), f32::from(geo.origin.y));
    let (x0, y) = (ox + geo.header_w + 1.0, oy + geo.bar_h + geo.header_h / 2.0);
    // Click column B's header 1 px inside its left edge, wobbling 1 px.
    ed.update(vcx, |e, cx| {
        e.grid_mouse_down(point(px(x0), px(y)), gpui::MouseButton::Left, 1, false, cx);
        e.grid_mouse_move(point(px(x0 + 1.0), px(y)), cx);
        e.grid_mouse_up(cx);
    });
    let w = ed.read_with(vcx, |e, _| {
        e.active.grid.as_ref().unwrap().view.cols.size(1)
    });
    assert!(w > 10.0, "clicking column B's header collapsed it to {w}px");
}

const NUMS: &str = "item,n,day\na,1,Mon\nb,5,Tue\nc,3,Wed\nd,8,Thu\n";

#[gpui::test]
fn regression_paste_over_filtered_range_writes_hidden_rows(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    scheme(&ed, cx, "(grid-filter-rows \"B\" \">\" 2)");
    assert_eq!(eval(&ed, cx, "(grid-row-visible? 1)"), "#f");
    scheme(&ed, cx, "(grid-select-range 1 0 4 0)");
    ed.update(cx, |_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("X".into()))
    });
    keys(&ed, cx, "ctrl-y");
    assert_eq!(
        cell(&ed, cx, 1, 0),
        "a",
        "paste overwrote a row the filter hides"
    );
}

#[gpui::test]
fn regression_paste_block_over_filtered_range_writes_hidden_rows(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    scheme(&ed, cx, "(grid-filter-rows \"B\" \">\" 4)");
    assert_eq!(eval(&ed, cx, "(grid-row-visible? 3)"), "#f");
    scheme(&ed, cx, "(grid-move-to 2 2)");
    ed.update(cx, |_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("P\nQ\nR\n".into()))
    });
    keys(&ed, cx, "ctrl-y");
    assert_eq!(cell(&ed, cx, 2, 2), "P");
    assert_eq!(cell(&ed, cx, 3, 2), "Q");
    assert_eq!(cell(&ed, cx, 4, 2), "R");
}

#[gpui::test]
fn regression_upcase_over_filtered_range(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    scheme(&ed, cx, "(grid-filter-rows \"B\" \">\" 2)");
    scheme(&ed, cx, "(grid-select-range 1 0 4 0)");
    keys(&ed, cx, "alt-u");
    assert_eq!(
        cell(&ed, cx, 1, 0),
        "a",
        "hidden row A2 must stay untouched"
    );
    assert_eq!(cell(&ed, cx, 2, 0), "B", "visible row A3 must be upcased");
}

#[gpui::test]
fn regression_mcp_grid_text(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, NUMS, false);
    scheme(&ed, cx, "(grid-set-cell 4 2 \"x\\ry\")");
    scheme(&ed, cx, "(grid-filter-rows \"B\" \">\" 4)");
    let out = ed.read_with(cx, |e, _| {
        e.mcp_buffer_text(None, None, None, false).unwrap()
    });
    assert!(!out.contains('\r'), "raw CR in grid_text output");
}

#[gpui::test]
fn regression_render_extremes_smoke(cx: &mut TestAppContext) {
    let (ed, vcx, _f) = setup_window(cx, "a,b,c\n1,2,3\n4,5,6\n");
    for src in [
        "(grid-set-zoom 10)",
        "(grid-move-to 5000000000 20000000000)",
        "(grid-set-zoom 400)",
        "(grid-freeze-rows 2)",
        "(grid-set-row-height 0 0)",
        "(grid-set-column-width 2147483647 0)",
        "(grid-set-zoom 10)",
        "(grid-filter-rows \"A\" \">\" 100)",
        "(grid-move-to 0 0)",
        "(grid-set-column-hidden 0 #t)",
        "(grid-set-column-hidden 1 #t)",
        "(grid-set-column-hidden 2 #t)",
        "(grid-set-row-height 1 100000)",
        "(grid-set-zoom 400)",
    ] {
        vscheme(&ed, vcx, src);
        let s = draw(&ed, vcx);
        assert!(s.cells.len() <= 200, "{src} drew {} cells", s.cells.len());
    }
}

// ---- typing formulas ------------------------------------------------------------

fn edit_text(ed: &Entity<Editor>, cx: &mut TestAppContext) -> Option<String> {
    ed.read_with(cx, |e, _| {
        e.active
            .grid
            .as_ref()
            .unwrap()
            .view
            .edit
            .as_ref()
            .map(|e| e.text.clone())
    })
}

#[gpui::test]
fn regression_enter_after_whole_column_ref_completes_function(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,2\n3,4\n", false);
    scheme(&ed, cx, "(grid-move-to 3 0)");
    keys(&ed, cx, "= s u m ( a : a");
    keys(&ed, cx, "enter");
    assert_eq!(edit_text(&ed, cx), None, "Enter didn't commit =SUM(B:B");
}

#[gpui::test]
fn regression_copy_formula_with_empty_result_cannot_paste(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,\n2,\n", false);
    scheme(
        &ed,
        cx,
        "(grid-set-cell 1 1 \"=IF(A2>5,\\\"big\\\",\\\"\\\")\")",
    );
    assert_eq!(cell(&ed, cx, 1, 1), "");
    scheme(&ed, cx, "(grid-move-to 1 1)");
    keys(&ed, cx, "alt-w");
    scheme(&ed, cx, "(grid-move-to 2 1)");
    clear_msgs(&ed, cx);
    keys(&ed, cx, "ctrl-y");
    assert!(is_formula(&ed, cx, 2, 1), "copied formula didn't paste");
}

#[gpui::test]
fn regression_copy_formula_block_with_empty_results(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b,c\n1,,\n2,,\n", false);
    scheme(&ed, cx, "(grid-set-cell 1 1 \"=IF(A2>5,1,\\\"\\\")\")");
    scheme(&ed, cx, "(grid-set-cell 2 1 \"=IF(A3>5,1,\\\"\\\")\")");
    scheme(&ed, cx, "(grid-select-range 1 1 2 1)");
    keys(&ed, cx, "alt-w");
    scheme(&ed, cx, "(grid-move-to 1 2)");
    clear_msgs(&ed, cx);
    keys(&ed, cx, "ctrl-y");
    assert!(
        is_formula(&ed, cx, 1, 2) && is_formula(&ed, cx, 2, 2),
        "formulas lost on paste"
    );
}

#[gpui::test]
fn regression_point_mode_lands_on_hidden_column(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b,c\n1,2,3\n", false);
    scheme(&ed, cx, "(grid-set-column-hidden 1 #t)");
    scheme(&ed, cx, "(grid-move-to 1 0)");
    keys(&ed, cx, "= right");
    assert_eq!(
        edit_text(&ed, cx).as_deref(),
        Some("=C2"),
        "pointed at hidden column B"
    );
}

#[gpui::test]
fn regression_arrowing_back_through_a_formula_moves_the_caret(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b,c\n1,2,3\n4,5,6\n", false);
    scheme(&ed, cx, "(grid-move-to 1 0)");
    // Typed fresh: right after `(` the arrows point.
    keys(&ed, cx, "= 1 * ( down");
    assert_eq!(edit_text(&ed, cx).as_deref(), Some("=1*(A3"));
    keys(&ed, cx, "ctrl-g");
    // Moving the caret back onto `*(` keeps the arrows on the text.
    keys(&ed, cx, "= 1 * ( 2 left left left right right");
    assert_eq!(edit_text(&ed, cx).as_deref(), Some("=1*(2"));
    // Typing an operator lets them point again.
    keys(&ed, cx, "ctrl-g = 1 * 2 left + down");
    assert_eq!(edit_text(&ed, cx).as_deref(), Some("=1*+A32"));
    keys(&ed, cx, "ctrl-g");
    // Opening a cell's existing formula starts in Edit mode.
    scheme(&ed, cx, "(grid-set-cell 1 2 \"=1-((1-0.1)*(\")");
    scheme(&ed, cx, "(grid-move-to 1 2)");
    scheme(&ed, cx, "(grid-edit-end)");
    keys(&ed, cx, "left left");
    assert_eq!(edit_text(&ed, cx).as_deref(), Some("=1-((1-0.1)*("));
    // A click on a cell still points it in.
    ed.update(cx, |e, _| {
        let g = e.active.grid.as_deref_mut().unwrap();
        let ed = g.view.edit.as_mut().unwrap();
        ed.end();
        assert!(!ed.arrows_point() && ed.point_eligible());
        ed.set_point((0, 0), (0, 0));
        assert!(ed.arrows_point(), "the arrows steer what a click pointed");
    });
}

#[test]
fn regression_unclosed_parens_quoted_sheet() {
    use sheets::formula::engine::store_formula;
    let got = super::grid::formula::stored_input("=SUM('Q (1)'!A1:A3");
    assert_eq!(got, store_formula("=SUM('Q (1)'!A1:A3)"));
}

#[test]
fn regression_call_context_quoted_sheet() {
    use sheets::formula::parse::call_context;
    let t = "=VLOOKUP(A1,'Q (1)'!A:B,";
    assert_eq!(call_context(t, t.len()), Some(("VLOOKUP".into(), 2)));
    let t = "=SUM('a,b'!A1,";
    assert_eq!(call_context(t, t.len()), Some(("SUM".into(), 1)));
}

// ---- Scheme API -------------------------------------------------------------------

#[gpui::test]
fn regression_grid_fn_shadowing_builtin_is_refused(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,2\n", false);
    clear_msgs(&ed, cx);
    scheme(&ed, cx, "(define-grid-function (SUM x) 42)");
    assert!(status(&ed, cx).contains("built-in"), "{}", status(&ed, cx));
    scheme(&ed, cx, "(grid-set-cell 1 2 \"=SUM(5)\")");
    assert_eq!(cell(&ed, cx, 1, 2), "5");
}

#[test]
fn regression_grid_fn_char_literal() {
    use crate::grid_fn::{GridFnEngine, GridFnOutcome};
    let (e, mut rx) = GridFnEngine::new();
    let src = format!(
        "(define (TABS) (string {}))",
        crate::grid_fn::write_datum(&macros_scheme::SchemeValue::Char('\t'))
    );
    e.define(src);
    e.call(1, "TABS", &[]);
    let start = std::time::Instant::now();
    loop {
        if let Ok(o) = rx.try_recv() {
            match o {
                GridFnOutcome::DefineFailed { error } => panic!("define failed: {error}"),
                GridFnOutcome::Called { result, .. } => {
                    assert_eq!(result, Ok(sheets::formula::value::Value::text("\t")));
                    break;
                }
            }
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(20));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn regression_write_datum_round_trip() {
    use macros_scheme::SchemeValue;
    for (v, expected) in [
        (SchemeValue::Char('\t'), "#\\\t"),
        (SchemeValue::Float(1.0), "1.0"),
        (SchemeValue::Float(1e21), "1e21"),
        (SchemeValue::Float(0.1), "0.1"),
        (SchemeValue::Char('('), "#\\("),
    ] {
        assert_eq!(crate::grid_fn::write_datum(&v), expected);
    }
}

#[gpui::test]
fn regression_set_cell_far_away_is_refused(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,2\n", false);
    clear_msgs(&ed, cx);
    scheme(&ed, cx, "(grid-set-cell 100000000 50000 \"x\")");
    assert!(
        status(&ed, cx).contains("Not written"),
        "expected far-away write refusal, got {:?}",
        status(&ed, cx)
    );
    clear_msgs(&ed, cx);
    scheme(&ed, cx, "(grid-insert-rows 0 1000)");
    assert_eq!(eval(&ed, cx, "(grid-dimensions)"), "(1002 2)");
}

// ---- range fill ------------------------------------------------------------

#[gpui::test]
fn regression_fill_down_keeps_literal_equals_text_as_text(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, LIT, false);
    // B3 holds the literal text "=1+1": filling it down must not make a
    // formula of it.
    scheme(&ed, cx, "(grid-select-range 2 1 3 1)");
    scheme(&ed, cx, "(grid-fill-down)");
    assert!(
        !is_formula(&ed, cx, 3, 1),
        "shows {:?}",
        cell(&ed, cx, 3, 1)
    );
    assert_eq!(cell(&ed, cx, 3, 1), "=1+1");
    // Nor the fill-selection commit (`'=…` is Excel's escape for it).
    scheme(&ed, cx, "(grid-select-range 1 0 2 0)");
    keys(&ed, cx, "' = 2 ctrl-enter");
    assert!(!is_formula(&ed, cx, 1, 0) && !is_formula(&ed, cx, 2, 0));
    assert_eq!(
        (cell(&ed, cx, 1, 0), cell(&ed, cx, 2, 0)),
        ("=2".into(), "=2".into())
    );
}

#[gpui::test]
fn regression_fill_down_over_whole_columns_spares_the_header(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "k,v\nx,1\ny,2\nz,3\n", false);
    // A whole-column selection starts at the header: fill from row 2.
    scheme(&ed, cx, "(grid-select-range 0 1 3 1)");
    scheme(&ed, cx, "(grid-fill-down)");
    assert_eq!(cell(&ed, cx, 0, 1), "v", "the header stays");
    assert_eq!(
        (cell(&ed, cx, 2, 1), cell(&ed, cx, 3, 1)),
        ("1".into(), "1".into())
    );
    // The fill-selection command leaves it alone too.
    scheme(&ed, cx, "(grid-select-range 0 0 3 0)");
    scheme(&ed, cx, "(grid-fill-selection)");
    assert_eq!(cell(&ed, cx, 0, 0), "k");
    assert_eq!(cell(&ed, cx, 1, 0), "z", "from the cursor cell, A4");
}

#[gpui::test]
fn regression_fill_cancel_and_formula_errors(cx: &mut TestAppContext) {
    let (ed, _f) = setup(cx, "a,b\n1,2\n3,4\n", false);
    // Typing over a range, then C-g, changes nothing.
    scheme(&ed, cx, "(grid-select-range 1 0 2 1)");
    keys(&ed, cx, "9 ctrl-g");
    assert_eq!(cell(&ed, cx, 1, 0), "1");
    assert_eq!(cell(&ed, cx, 2, 1), "4");
    scheme(&ed, cx, "(grid-set-cell 2 1 \"=A1\")");
    scheme(&ed, cx, "(grid-select-range 2 0 2 1)");
    scheme(&ed, cx, "(grid-fill-right)");
    assert_eq!(cell(&ed, cx, 2, 1), "3", "B3 from A3, a value");
    // `=A1` typed in B3 and committed over A2:B3: A2's copy moves up a row
    // and left a column, off the sheet.
    scheme(&ed, cx, "(grid-select-range 1 0 2 1)");
    keys(&ed, cx, "= a 1 ctrl-enter");
    assert_eq!(cell(&ed, cx, 1, 0), "#REF!", "{:?}", stored(&ed, cx, 1, 0));
    assert_eq!(cell(&ed, cx, 2, 0), "#REF!", "A3 = A1 one column left");
}
