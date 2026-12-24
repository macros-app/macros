//! End-to-end grid-buffer test suites, split by domain.

use gpui::{Entity, TestAppContext};

use super::grid::SHEET;
use super::test_harness::{
    KeyStyle, TempFile, grid_cell as cell, grid_cursor as cursor, grid_keys as keys,
    grid_save as save, grid_setup, headless_eval, headless_scheme as scheme, headless_settle,
    headless_submit as submit,
};
use super::*;

mod commands_and_filter;
mod concurrency_and_regressions;
mod core;
mod find_replace_and_paste;
mod formats_and_fill;
mod formulas;
mod sheet_tabs;
mod window_ui;

pub(super) const CSV: &str = "name,qty,note\napple,3,\"red, crisp\"\npear,007,\nfig,12,ok\n";
pub(super) const NUMS: &str = "item,n,day\na,1,Mon\nb,5,Tue\nc,3,Wed\nd,8,Thu\n";

pub(super) fn fmt(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> sheets::grid::cellfmt::CellFmt {
    editor.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().formats.get(r, c))
}

pub(super) fn setup(cx: &mut TestAppContext, csv: &str, evil: bool) -> (Entity<Editor>, TempFile) {
    grid_setup(
        cx,
        "grid-e2e",
        csv,
        if evil {
            KeyStyle::Evil
        } else {
            KeyStyle::Emacs
        },
    )
}

pub(super) fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    headless_settle(editor, cx, 6);
}

pub(super) fn eval(editor: &Entity<Editor>, cx: &mut TestAppContext, src: &str) -> String {
    headless_eval(editor, cx, src)
}

pub(super) fn source(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> String {
    editor.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().source(r, c).to_string()
    })
}

pub(super) fn clipboard(editor: &Entity<Editor>, cx: &mut TestAppContext, text: &str) {
    editor.update(cx, |_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.into()));
    });
}
