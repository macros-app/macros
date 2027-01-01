//! Shared spreadsheet (grid) wire-protocol adapters between `sheets` and
//! `multiplexer-protocol`.
//!
//! Used by both the GUI multiplexer host (`src/editor/multiplexer_host`),
//! the headless daemon (`src/multiplexer/daemon`), and the remote client
//! (`src/editor/multiplexer_client`).

use sheets::FormulaEngine;
use sheets::grid::cellfmt::{ARGB, CellFmt, CellFormats, NumCode};
use sheets::grid::model::Workbook;

use super::protocol::{GridMutation, GridViewportData, WireCellStyle, WireGridCell};

/// Apply a wire cell style to a local [`CellFmt`].
pub fn apply_wire_cell_style(fmt: &mut CellFmt, style: &WireCellStyle) {
    fmt.bold = style.bold;
    fmt.wrap = style.wrap;
    fmt.num = style.num_fmt.as_deref().and_then(NumCode::intern);
}

/// Serialize one cell `(row, col)` of `wb` / `formulas` / `formats` into a [`WireGridCell`].
pub fn wire_grid_cell(
    wb: &Workbook,
    formulas: &FormulaEngine,
    formats: &CellFormats,
    wb_sheet: usize,
    row: usize,
    col: usize,
) -> WireGridCell {
    let raw_stored = wb.cell(wb_sheet, row, col);
    let raw_shown = sheets::formula::engine::display_text(raw_stored);
    let display = if let Some(shown) = formulas.shown(row, col) {
        shown.to_string()
    } else if let Some(val) = formulas.result(row, col) {
        val.to_string()
    } else {
        raw_shown.to_string()
    };
    let raw = (display != raw_shown).then(|| raw_shown.to_string());
    let f = formats.get(row, col);
    let style = (f != CellFmt::default()).then(|| WireCellStyle {
        bold: f.bold,
        fg: f
            .text
            .and_then(|i| ARGB.get(i as usize).map(|&c| c & 0x00FF_FFFF)),
        bg: f
            .fill
            .and_then(|i| ARGB.get(i as usize).map(|&c| c & 0x00FF_FFFF)),
        num_fmt: f.num.map(|n| n.code().to_string()),
        wrap: f.wrap,
    });
    WireGridCell {
        row,
        col,
        display,
        raw,
        style,
    }
}

/// Build a bounded [`GridViewportData`] slice from `wb` / `formulas` / `formats`.
///
/// `wire_sheet` is the sheet index placed in the returned [`GridViewportData`],
/// while `wb_sheet` is the sheet index within `wb` (0 for single-sheet
/// `HeadlessGridSheet` workbooks, or `wire_sheet` for multi-sheet workbooks).
#[allow(clippy::too_many_arguments)]
pub fn build_grid_viewport(
    wb: &Workbook,
    formulas: &FormulaEngine,
    formats: &CellFormats,
    wire_sheet: usize,
    wb_sheet: usize,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
) -> GridViewportData {
    let max_r = wb
        .used_rows(wb_sheet)
        .min(row_end)
        .min(row_start.saturating_add(500));
    let max_c = wb
        .used_cols(wb_sheet)
        .min(col_end)
        .min(col_start.saturating_add(128));
    let mut cells = Vec::new();
    for r in row_start..max_r {
        for c in col_start..max_c {
            let cell = wire_grid_cell(wb, formulas, formats, wb_sheet, r, c);
            if !cell.display.is_empty() || cell.raw.is_some() || cell.style.is_some() {
                cells.push(cell);
            }
        }
    }
    GridViewportData {
        sheet: wire_sheet,
        row_start,
        row_end: max_r,
        col_start,
        col_end: max_c,
        cells,
    }
}

/// Result of applying a single-sheet [`GridMutation`] to a [`Workbook`] + [`CellFormats`].
pub struct GridSheetMutationOutcome {
    pub changed_coords: Vec<(usize, usize)>,
    pub invalidate_viewport: bool,
    pub meta_changed: bool,
    pub saw_formula: bool,
}

/// Apply any sheet-scoped [`GridMutation`] variant (`SetCell`, `ClearRange`,
/// `InsertRows`, `DeleteRows`, `InsertCols`, `DeleteCols`, `SortCol`,
/// `SetCellStyle`, `RenameSheet`) to `wb` (at sheet index `wb_sheet`) and
/// `formats`. Returns `None` for workbook-level variants (`AddSheet`,
/// `DeleteSheet`), which callers handle according to their workbook model.
pub fn apply_grid_sheet_mutation(
    wb: &mut Workbook,
    formats: &mut CellFormats,
    wb_sheet: usize,
    op: GridMutation,
    store_input: fn(&str) -> String,
) -> Option<GridSheetMutationOutcome> {
    let mut changed_coords = Vec::new();
    let mut invalidate_viewport = false;
    let mut meta_changed = false;
    let mut saw_formula = false;

    match op {
        GridMutation::SetCell {
            row, col, input, ..
        } => {
            let stored = store_input(&input);
            if sheets::formula::engine::is_formula(&stored) {
                saw_formula = true;
            }
            wb.set_cell(wb_sheet, row, col, &stored);
            changed_coords.push((row, col));
        }
        GridMutation::ClearRange {
            row_start,
            col_start,
            row_end,
            col_end,
            ..
        } => {
            let mut batch = Vec::new();
            for r in row_start..row_end.min(row_start.saturating_add(10_000)) {
                for c in col_start..col_end.min(col_start.saturating_add(256)) {
                    batch.push((r, c, String::new()));
                    changed_coords.push((r, c));
                }
            }
            wb.set_cells(wb_sheet, &batch);
        }
        GridMutation::InsertRows { at, count, .. } => {
            wb.insert_rows(wb_sheet, at, count.min(1000));
            invalidate_viewport = true;
            meta_changed = true;
        }
        GridMutation::DeleteRows { at, count, .. } => {
            wb.delete_rows(wb_sheet, at, count.min(1000));
            invalidate_viewport = true;
            meta_changed = true;
        }
        GridMutation::InsertCols { at, count, .. } => {
            wb.insert_cols(wb_sheet, at, count.min(256));
            invalidate_viewport = true;
            meta_changed = true;
        }
        GridMutation::DeleteCols { at, count, .. } => {
            wb.delete_cols(wb_sheet, at, count.min(256));
            invalidate_viewport = true;
            meta_changed = true;
        }
        GridMutation::SortCol { col, ascending, .. } => {
            let header = wb.header(wb_sheet);
            wb.sort_by_column(wb_sheet, col, ascending, header);
            invalidate_viewport = true;
        }
        GridMutation::SetCellStyle {
            row, col, style, ..
        } => {
            let mut fmt = formats.get(row, col);
            apply_wire_cell_style(&mut fmt, &style);
            formats.set(row, col, fmt);
            changed_coords.push((row, col));
        }
        GridMutation::RenameSheet { name, .. } => {
            wb.rename_sheet(wb_sheet, &name);
            meta_changed = true;
        }
        GridMutation::AddSheet { .. } | GridMutation::DeleteSheet { .. } => return None,
    }

    Some(GridSheetMutationOutcome {
        changed_coords,
        invalidate_viewport,
        meta_changed,
        saw_formula,
    })
}
