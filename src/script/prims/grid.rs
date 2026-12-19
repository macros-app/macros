//! The grid (CSV / spreadsheet) primitives: which files open as a grid, and
//! the grid customization API (see `scheme/grid.scm` for the overview).

use std::sync::Arc;
use steel::rvals::SteelVal;

use super::*;

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared {
        queue, snapshot, ..
    } = ctx;
    reg.section(Section::Editing);
    // Grid buffers: which file extensions open as a grid, and jumping to an
    // address (`C7`, `B2:D9`) from Scheme.
    {
        let q = queue.clone();
        reg.register_fn("grid-extensions", move |StringList(exts): StringList| {
            q.push(EditorCommand::GridExtensions(exts))
        });
    }
    register_unary(
        reg,
        queue,
        "grid-goto-address",
        EditorCommand::GridGotoAddress,
    );

    reg.section(Section::Grid);
    register_grid_api(reg, queue, snapshot);
}

/// The grid customization API (see `scheme/grid.scm` for the overview):
/// reads from the published [`GridSnapshot`], and queued
/// [`GridOp`](crate::grid::cmd::GridOp)s for edits, structure, view, and
/// declarative styling. Column arguments take a 0-based index or a column
/// name (`"C"` / `'C`); rows are 0-based.
fn register_grid_api(reg: &mut Registrar, queue: &Queue, snapshot: &SharedSnapshot) {
    use crate::grid::cmd::GridOp;
    let push = |queue: &Queue| {
        let q = queue.clone();
        move |op: GridOp| q.push(EditorCommand::GridOp(op))
    };
    // --- reads ------------------------------------------------------------
    register_snapshot_read(reg, snapshot, "grid-buffer?", |s| s.grid.is_some());
    register_snapshot_read(reg, snapshot, "grid-cursor", |s| {
        s.grid
            .as_ref()
            .map_or_else(Vec::new, |g| vec![g.cursor.0, g.cursor.1])
    });
    register_snapshot_read(reg, snapshot, "grid-selection", |s| {
        s.grid.as_ref().map_or_else(Vec::new, |g| {
            let (a, b, c, d) = g.selection;
            vec![a, b, c, d]
        })
    });
    register_snapshot_read(reg, snapshot, "grid-dimensions", |s| {
        s.grid
            .as_ref()
            .map_or_else(Vec::new, |g| vec![g.rows, g.cols])
    });
    register_snapshot_read(reg, snapshot, "grid-current-value", |s| {
        s.grid.as_ref().map(|g| g.value.clone()).unwrap_or_default()
    });
    register_snapshot_read(reg, snapshot, "grid-header?", |s| {
        s.grid.as_ref().is_some_and(|g| g.header)
    });
    register_snapshot_read(reg, snapshot, "grid-header-names", |s| {
        s.grid
            .as_ref()
            .map(|g| g.header_names.clone())
            .unwrap_or_default()
    });
    // `(grid-sheets)`: an .xlsx grid's sheet names, in workbook order (empty
    // for a CSV). `(grid-open-sheet name)` shows one.
    register_snapshot_read(reg, snapshot, "grid-sheets", |s| {
        s.grid
            .as_ref()
            .map(|g| g.sheets.clone())
            .unwrap_or_default()
    });
    // `(grid-current-sheet)`: the name of the sheet this grid shows ("" for
    // a CSV).
    register_snapshot_read(reg, snapshot, "grid-current-sheet", |s| {
        s.grid
            .as_ref()
            .and_then(|g| g.sheet.clone())
            .unwrap_or_default()
    });
    register_snapshot_read(reg, snapshot, "grid-frozen-rows", |s| {
        s.grid.as_ref().map_or(0, |g| g.frozen_rows)
    });
    register_snapshot_read(reg, snapshot, "grid-frozen-columns", |s| {
        s.grid.as_ref().map_or(0, |g| g.frozen_cols)
    });
    register_snapshot_read(reg, snapshot, "grid-zoom", |s| {
        s.grid.as_ref().map_or(100.0, |g| g.zoom)
    });
    register_snapshot_read(reg, snapshot, "grid-editing?", |s| {
        s.grid.as_ref().is_some_and(|g| g.editing)
    });
    {
        let shared = snapshot.clone();
        reg.register_fn("grid-column-type", move |col: SteelVal| -> String {
            let snap = shared.load();
            match (snap.grid.as_ref(), steel_col(&col)) {
                (Some(g), Some(c)) => g.col_types.get(c).cloned().unwrap_or_else(|| "text".into()),
                _ => String::new(),
            }
        });
    }
    // --- data -------------------------------------------------------------
    let p = push(queue);
    reg.register_fn(
        "grid-set-cell",
        move |row: SteelVal, col: SteelVal, value: SteelVal| {
            p(GridOp::SetCells(vec![match steel_cell_text(&value) {
                Some(text) => (steel_index(&row), steel_col(&col), text),
                None => (None, None, String::new()),
            }]))
        },
    );
    let p = push(queue);
    reg.register_fn("grid-set-cells", move |cells: SteelVal| {
        let items = steel_list(&cells).unwrap_or_default();
        let triples = items
            .iter()
            .map(|item| {
                // An item that isn't `(row col value)` with a value a cell
                // can hold is reported as skipped (invalid position).
                let parts = steel_list(item).unwrap_or_default();
                match (
                    parts.first(),
                    parts.get(1),
                    parts.get(2).and_then(steel_cell_text),
                ) {
                    (Some(r), Some(c), Some(text)) => (steel_index(r), steel_col(c), text),
                    _ => (None, None, String::new()),
                }
            })
            .collect();
        p(GridOp::SetCells(triples))
    });
    let p = push(queue);
    reg.register_fn(
        "grid-insert-rows",
        move |at: SteelVal, NonNeg(n): NonNeg| {
            p(GridOp::InsertRows {
                at: steel_index(&at),
                n,
            })
        },
    );
    let p = push(queue);
    reg.register_fn(
        "grid-delete-rows",
        move |at: SteelVal, NonNeg(n): NonNeg| {
            p(GridOp::DeleteRows {
                at: steel_index(&at),
                n,
            })
        },
    );
    let p = push(queue);
    reg.register_fn(
        "grid-insert-columns",
        move |at: SteelVal, NonNeg(n): NonNeg| {
            p(GridOp::InsertCols {
                at: steel_col(&at),
                n,
            })
        },
    );
    let p = push(queue);
    reg.register_fn(
        "grid-delete-columns",
        move |at: SteelVal, NonNeg(n): NonNeg| {
            p(GridOp::DeleteCols {
                at: steel_col(&at),
                n,
            })
        },
    );
    let p = push(queue);
    reg.register_fn("grid-sort", move |col: SteelVal, descending: bool| {
        p(GridOp::Sort {
            col: steel_col(&col),
            descending,
            kind: crate::grid::model::SortKind::Auto,
        })
    });
    // `(grid-sort-as col descending? 'numeric)` — compare as 'alpha,
    // 'numeric, 'time, or 'auto (the column's inferred type).
    let p = push(queue);
    reg.register_fn(
        "grid-sort-as",
        move |col: SteelVal, descending: bool, kind: SteelVal| -> Result<(), String> {
            use crate::grid::model::SortKind;
            let kind = match steel_name(&kind).as_str() {
                "auto" | "" => SortKind::Auto,
                "alpha" | "text" => SortKind::Alpha,
                "numeric" | "number" => SortKind::Numeric,
                "time" | "date" => SortKind::Time,
                other => {
                    return Err(format!(
                        "grid-sort-as: sort as 'alpha, 'numeric, 'time or 'auto, not {other:?}"
                    ));
                }
            };
            p(GridOp::Sort {
                col: steel_col(&col),
                descending,
                kind,
            });
            Ok(())
        },
    );
    let p = push(queue);
    reg.register_fn(
        "grid-read-range",
        move |range: String, callback: SteelVal| {
            p(GridOp::ReadRange {
                range,
                callback: steel_name(&callback),
            })
        },
    );
    // `(grid-remove-duplicates-impl cols)` — what `grid-remove-duplicates`
    // (grid.scm) runs: cols is a list of header names, letters or indices,
    // one string ("email, name"), or '() / #f for the default columns.
    let p = push(queue);
    reg.register_fn(
        "grid-remove-duplicates-impl",
        move |cols: SteelVal| -> Result<(), String> {
            use crate::grid::cmd::ColName;
            let one = |v: &SteelVal| -> Result<Vec<ColName>, String> {
                match v {
                    SteelVal::StringV(s) | SteelVal::SymbolV(s) => Ok(s
                        .split(',')
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(|t| ColName::Name(t.to_string()))
                        .collect()),
                    other => steel_index(other)
                        .map(|i| vec![ColName::Index(i)])
                        .ok_or_else(|| format!("grid-remove-duplicates: not a column: {other}")),
                }
            };
            let names = match &cols {
                SteelVal::BoolV(false) => Vec::new(),
                SteelVal::ListV(items) => {
                    let mut names = Vec::new();
                    for item in items.iter() {
                        names.extend(one(item)?);
                    }
                    names
                }
                other => one(other)?,
            };
            p(GridOp::RemoveDuplicates(
                (!names.is_empty()).then_some(names),
            ));
            Ok(())
        },
    );
    // --- view -------------------------------------------------------------
    let p = push(queue);
    reg.register_fn("grid-move-to", move |row: SteelVal, col: SteelVal| {
        p(GridOp::MoveTo {
            row: steel_index(&row),
            col: steel_col(&col),
        })
    });
    let p = push(queue);
    reg.register_fn(
        "grid-select-range",
        move |r0: SteelVal, c0: SteelVal, r1: SteelVal, c1: SteelVal| {
            p(GridOp::Select {
                r0: steel_index(&r0),
                c0: steel_col(&c0),
                r1: steel_index(&r1),
                c1: steel_col(&c1),
            })
        },
    );
    let p = push(queue);
    reg.register_fn(
        "grid-set-column-width",
        move |col: SteelVal, px: SteelVal| {
            p(GridOp::ColumnWidth {
                col: steel_col(&col),
                px: steel_f64(&px).unwrap_or(f64::NAN),
            })
        },
    );
    let p = push(queue);
    reg.register_fn("grid-set-row-height", move |row: SteelVal, px: SteelVal| {
        p(GridOp::RowHeight {
            row: steel_index(&row),
            px: steel_f64(&px).unwrap_or(f64::NAN),
        })
    });
    let p = push(queue);
    reg.register_fn("grid-freeze-rows", move |NonNeg(n): NonNeg| {
        p(GridOp::Freeze(n))
    });
    let p = push(queue);
    reg.register_fn("grid-freeze-columns", move |NonNeg(n): NonNeg| {
        p(GridOp::FreezeCols(n))
    });
    let p = push(queue);
    reg.register_fn("grid-set-header", move |on: bool| p(GridOp::SetHeader(on)));
    let p = push(queue);
    reg.register_fn("grid-set-zoom", move |percent: SteelVal| {
        p(GridOp::Zoom(steel_f64(&percent).unwrap_or(f64::NAN)))
    });
    // --- styling ----------------------------------------------------------
    let p = push(queue);
    reg.register_fn("grid-column-face", move |col: SteelVal, face: SteelVal| {
        p(GridOp::ColumnFace {
            col: steel_col(&col),
            face: steel_name(&face),
        })
    });
    let p = push(queue);
    reg.register_fn(
        "grid-format-column",
        move |col: SteelVal, format: String| {
            p(GridOp::FormatColumn {
                col: steel_col(&col),
                format,
            })
        },
    );
    for (name, row) in [
        ("grid-highlight-rule", false),
        ("grid-row-highlight-rule", true),
    ] {
        let p = push(queue);
        reg.register_fn(
            name,
            move |col: SteelVal, op: SteelVal, value: SteelVal, face: SteelVal| {
                p(GridOp::HighlightRule {
                    col: steel_col(&col),
                    op: steel_name(&op),
                    value: steel_value_text(&value),
                    face: steel_name(&face),
                    row,
                })
            },
        );
    }
    let p = push(queue);
    reg.register_fn("grid-clear-styles", move || p(GridOp::ClearStyles));
    let p = push(queue);
    reg.register_fn(
        "grid-set-cell-face",
        move |row: SteelVal, col: SteelVal, face: SteelVal| {
            p(GridOp::CellFace {
                row: steel_index(&row),
                col: steel_col(&col),
                face: steel_name(&face),
            })
        },
    );
    let p = push(queue);
    reg.register_fn("grid-clear-cell-faces", move || p(GridOp::ClearCellFaces));
    // `(grid-set-cell-bold row col #t)`: make a cell bold, or not — hand-set
    // formatting, as `grid-toggle-bold` does. It follows the cell through
    // sorts and row/column edits and undoes; it saves only to .xlsx (a
    // formatted CSV saves as .xlsx).
    let p = push(queue);
    reg.register_fn(
        "grid-set-cell-bold",
        move |row: SteelVal, col: SteelVal, on: bool| {
            p(GridOp::CellFormat {
                row: steel_index(&row),
                col: steel_col(&col),
                bold: Some(on),
                text: None,
                fill: None,
                num: None,
                wrap: None,
                bad_color: None,
            })
        },
    );
    // `(grid-set-cell-wrap row col #t)`: Wrap Text on a cell, or off — as
    // `grid-toggle-wrap` does. The text wraps within the column and the row
    // grows to fit, unless its height was set by hand.
    let p = push(queue);
    reg.register_fn(
        "grid-set-cell-wrap",
        move |row: SteelVal, col: SteelVal, on: bool| {
            p(GridOp::CellFormat {
                row: steel_index(&row),
                col: steel_col(&col),
                bold: None,
                text: None,
                fill: None,
                num: None,
                wrap: Some(on),
                bad_color: None,
            })
        },
    );
    // `(grid-set-cell-text-color row col 'red)` /
    // `(grid-set-cell-fill-color row col 'yellow)`: a cell's hand-set text or
    // fill color, one of red orange yellow green blue purple; #f or 'none
    // removes it. A theme face `grid-<color>` overrides a color.
    for (name, fill) in [
        ("grid-set-cell-text-color", false),
        ("grid-set-cell-fill-color", true),
    ] {
        let p = push(queue);
        reg.register_fn(
            name,
            move |row: SteelVal, col: SteelVal, color: SteelVal| {
                let (color, bad_color) = steel_palette_color(&color);
                p(GridOp::CellFormat {
                    row: steel_index(&row),
                    col: steel_col(&col),
                    bold: None,
                    text: (!fill).then_some(color),
                    fill: fill.then_some(color),
                    num: None,
                    wrap: None,
                    bad_color,
                })
            },
        );
    }
    // `(grid-set-cell-number-format row col "currency")`: a cell's hand-set
    // number format — a preset (general number currency percent date text)
    // or an Excel format code like "#,##0.0" or "d mmm yyyy". It changes
    // only how the cell is shown; "general" removes it.
    let p = push(queue);
    reg.register_fn(
        "grid-set-cell-number-format",
        move |row: SteelVal, col: SteelVal, code: SteelVal| {
            p(GridOp::CellFormat {
                row: steel_index(&row),
                col: steel_col(&col),
                bold: None,
                text: None,
                fill: None,
                num: Some(steel_name(&code)),
                wrap: None,
                bad_color: None,
            })
        },
    );
    // `(grid-set-number-format "currency")`: the same on the selection (or
    // the cursor cell), as one undo step — what `grid-number-format` calls.
    let p = push(queue);
    reg.register_fn("grid-set-number-format", move |code: SteelVal| {
        p(GridOp::NumberFormat(steel_name(&code)))
    });
    // `(grid-open-sheet "Costs")`: show another sheet of this grid's .xlsx
    // workbook (any case). The first sheet is the file's own buffer; others
    // open as buffers named like `report.xlsx<Costs>`, reused while open.
    let p = push(queue);
    reg.register_fn("grid-open-sheet", move |name: String| {
        p(GridOp::OpenSheet(name))
    });
    // The workbook's sheets (wrapped by `grid-add-sheet`, `grid-rename-sheet`,
    // `grid-delete-sheet` and `grid-move-sheet` in grid.scm, which prompt
    // when called without arguments). Each is one undo step.
    // `(grid-add-sheet-impl "Costs")`: add an empty sheet ("" = SheetN).
    let p = push(queue);
    reg.register_fn("grid-add-sheet-impl", move |name: String| {
        p(GridOp::AddSheet(name))
    });
    // `(grid-rename-sheet-impl "Costs" "Q1 Sales")` ("" = the sheet shown),
    // rewriting every reference to it.
    let p = push(queue);
    reg.register_fn("grid-rename-sheet-impl", move |from: String, to: String| {
        p(GridOp::RenameSheet { from, to })
    });
    // `(grid-delete-sheet-impl "Costs")` ("" = the sheet shown), without
    // asking; references to it become #REF!.
    let p = push(queue);
    reg.register_fn("grid-delete-sheet-impl", move |name: String| {
        p(GridOp::DeleteSheet(name))
    });
    // `(grid-move-sheet-impl -1)`: move the sheet shown one place left.
    let p = push(queue);
    reg.register_fn("grid-move-sheet-impl", move |by: isize| {
        p(GridOp::MoveSheet(by))
    });
    // `(grid-clear-cell-formats)`: remove all hand-set bold, colors and
    // number formats from this grid (one undo step).
    let p = push(queue);
    reg.register_fn("grid-clear-cell-formats", move || {
        p(GridOp::ClearCellFormats)
    });
    // `(grid-stripe-rows 'face)`, `(grid-stripe-rows #t)` (the `grid-stripe`
    // face), `(grid-stripe-rows #f)` (off).
    let p = push(queue);
    reg.register_fn("grid-stripe-rows", move |face: SteelVal| {
        p(GridOp::Stripe(match &face {
            SteelVal::BoolV(false) => None,
            SteelVal::BoolV(true) => Some("grid-stripe".into()),
            other => Some(steel_name(other)),
        }))
    });
    let p = push(queue);
    reg.register_fn("grid-header-face", move |face: SteelVal| {
        p(GridOp::HeaderFace(steel_name(&face)))
    });
    let p = push(queue);
    reg.register_fn(
        "grid-column-align",
        move |col: SteelVal, align: SteelVal| {
            p(GridOp::Align {
                col: steel_col(&col),
                align: steel_name(&align),
            })
        },
    );
    // `(grid-set-column-hidden col #t)`; the `grid-hide-column` /
    // `grid-show-columns` commands act on the cursor's or selected columns.
    let p = push(queue);
    reg.register_fn(
        "grid-set-column-hidden",
        move |col: SteelVal, hidden: bool| {
            p(GridOp::HideColumn {
                col: steel_col(&col),
                hidden,
            })
        },
    );
    // --- filtering ---------------------------------------------------------
    let p = push(queue);
    reg.register_fn(
        "grid-filter-rows",
        move |col: SteelVal, op: SteelVal, value: SteelVal| {
            p(GridOp::Filter {
                col: steel_col(&col),
                op: steel_name(&op),
                value: steel_value_text(&value),
            })
        },
    );
    register_snapshot_read(reg, snapshot, "grid-filtered?", |s| {
        s.grid.as_ref().is_some_and(|g| g.filter.is_some())
    });
    register_snapshot_read(reg, snapshot, "grid-visible-row-count", |s| {
        s.grid.as_ref().map_or(0, |g| g.visible_rows)
    });
    {
        let shared = snapshot.clone();
        reg.register_fn("grid-row-visible?", move |row: SteelVal| -> bool {
            let snap = shared.load();
            let (Some(g), Some(r)) = (snap.grid.as_ref(), steel_index(&row)) else {
                return false;
            };
            g.filter.as_ref().is_none_or(|o| o.contains(r))
        });
    }
    // --- completion --------------------------------------------------------
    let p = push(queue);
    reg.register_fn(
        "grid-column-choices",
        move |col: SteelVal, StringList(values): StringList| {
            p(GridOp::Choices {
                col: steel_col(&col),
                values,
            })
        },
    );
    // --- synchronous cell reads -------------------------------------------
    // From a copy published with the snapshot (re-made only after an edit),
    // for grids up to a million cells; bigger ones use `grid-read-range`.
    let cells_of = |s: &EditorSnapshot| -> Result<Arc<crate::grid::model::CellsSnapshot>, String> {
        let g = s
            .grid
            .as_ref()
            .ok_or("grid: the current buffer is not a grid")?;
        g.cells.clone().ok_or_else(|| {
            "grid: too large (or still loading) for synchronous reads; use grid-read-range"
                .to_string()
        })
    };
    {
        let shared = snapshot.clone();
        reg.register_fn(
            "grid-cell",
            move |row: SteelVal, col: SteelVal| -> Result<String, String> {
                let cells = cells_of(&shared.load())?;
                match (steel_index(&row), steel_col(&col)) {
                    (Some(r), Some(c)) => Ok(cells.cell(r, c).to_string()),
                    _ => Err("grid-cell: invalid row/column".into()),
                }
            },
        );
    }
    {
        let shared = snapshot.clone();
        // Column values below the header (all rows when there is none).
        reg.register_fn(
            "grid-column-values",
            move |col: SteelVal| -> Result<Vec<String>, String> {
                let snap = shared.load();
                let cells = cells_of(&snap)?;
                let header = snap.grid.as_ref().is_some_and(|g| g.header);
                let c = steel_col(&col).ok_or("grid-column-values: invalid column")?;
                Ok((usize::from(header)..cells.rows())
                    .map(|r| cells.cell(r, c).to_string())
                    .collect())
            },
        );
    }
    {
        let shared = snapshot.clone();
        reg.register_fn(
            "grid-row-values",
            move |row: SteelVal| -> Result<Vec<String>, String> {
                let cells = cells_of(&shared.load())?;
                let r = steel_index(&row).ok_or("grid-row-values: invalid row")?;
                Ok((0..cells.cols())
                    .map(|c| cells.cell(r, c).to_string())
                    .collect())
            },
        );
    }
    {
        // `(grid-replace-matches from to mode (r0 c0 r1 c1))` → the cells in
        // the range (rows a filter hides skipped) that replacing would
        // change, as `((row col old new) …)` in reading order — or an error
        // message string (bad regexp, empty FROM). `mode`: 'literal 'regexp
        // 'raw 'raw-first (see `crate::grid::replace::Mode`). A formula
        // matches by its source text. Changes nothing: the replace commands
        // in grid.scm write the result with grid-set-cells.
        let shared = snapshot.clone();
        reg.register_fn(
            "grid-replace-matches",
            move |from: String, to: String, mode: SteelVal, range: SteelVal| -> SteelVal {
                use crate::grid::replace::{Mode, Replacer};
                let err = |m: String| SteelVal::StringV(m.into());
                let snap = shared.load();
                let cells = match cells_of(&snap) {
                    Ok(c) => c,
                    Err(e) => return err(e),
                };
                let Some(mode) = Mode::parse(&steel_name(&mode)) else {
                    return err(
                        "grid-replace-matches: mode must be literal, regexp, raw or raw-first"
                            .into(),
                    );
                };
                let bounds: Vec<usize> = steel_list(&range)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(steel_index)
                    .collect();
                let [r0, c0, r1, c1] = bounds[..] else {
                    return err("grid-replace-matches: range must be (r0 c0 r1 c1)".into());
                };
                let replacer = match Replacer::new(&from, &to, mode) {
                    Ok(r) => r,
                    Err(e) => return err(e),
                };
                let filter = snap.grid.as_ref().and_then(|g| g.filter.clone());
                let shown = |r: usize| filter.as_ref().is_none_or(|o| o.contains(r));
                if cells.rows() == 0 || cells.cols() == 0 {
                    return SteelVal::ListV(Vec::new().into());
                }
                let r1 = r1.min(cells.rows() - 1);
                let c1 = c1.min(cells.cols() - 1);
                let mut hits = Vec::new();
                for r in (r0..=r1).filter(|&r| shown(r)) {
                    for c in c0..=c1 {
                        let old = cells.cell(r, c);
                        if let Some(new) = replacer.apply(&old) {
                            hits.push(SteelVal::ListV(
                                vec![
                                    SteelVal::IntV(r as isize),
                                    SteelVal::IntV(c as isize),
                                    SteelVal::StringV(old.as_ref().into()),
                                    SteelVal::StringV(new.into()),
                                ]
                                .into(),
                            ));
                        }
                    }
                }
                SteelVal::ListV(hits.into())
            },
        );
    }
    // --- editor-wide options ----------------------------------------------
    let option = |queue: &Queue| {
        let q = queue.clone();
        move |o: crate::grid::cmd::GridOption| q.push(EditorCommand::GridOption(o))
    };
    use crate::grid::cmd::GridOption as O;
    let o = option(queue);
    reg.register_fn("grid-function-timeout", move |secs: SteelVal| {
        o(O::FunctionTimeout(steel_f64(&secs).unwrap_or(f64::NAN)))
    });
    // `define-grid-function` / `define-grid-helper` (scheme/grid.scm) hand
    // the definition's datum here; it travels to the grid-function
    // interpreter as source text.
    {
        let q = queue.clone();
        reg.register_fn(
            "grid-register-function",
            move |kind: String, name: String, datum: SteelVal| {
                q.push(EditorCommand::GridRegisterFunction {
                    name,
                    source: crate::grid_fn::write_datum(&datum),
                    helper: kind == "helper",
                })
            },
        );
    }
    register_snapshot_read(reg, snapshot, "grid-formula", |s| {
        s.grid
            .as_ref()
            .and_then(|g| g.formula.clone())
            .map_or(SteelVal::BoolV(false), |f| SteelVal::StringV(f.into()))
    });
    let o = option(queue);
    reg.register_fn("grid-default-column-width", move |px: SteelVal| {
        o(O::DefaultColumnWidth(steel_f64(&px).unwrap_or(f64::NAN)))
    });
    let o = option(queue);
    reg.register_fn("grid-max-autofit-width", move |px: SteelVal| {
        o(O::MaxAutofitWidth(steel_f64(&px).unwrap_or(f64::NAN)))
    });
    // `(grid-auto-header 'detect)` sniffs row 1; #t / #f force it.
    let o = option(queue);
    reg.register_fn("grid-auto-header", move |v: SteelVal| {
        o(O::AutoHeader(match v {
            SteelVal::BoolV(b) => Some(b),
            _ => None,
        }))
    });
    let o = option(queue);
    reg.register_fn("grid-truncate-indicator", move |s: String| {
        o(O::TruncateIndicator(s))
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::grid::cmd::{ColName, GridOp, GridOption};
    use crate::grid::model::{SortKind, Workbook};
    use crate::script::{EditorCommand, EditorSnapshot, GridSnapshot, ScriptEngine};

    /// An engine whose active buffer is a 3×2 grid with a header row.
    fn grid_engine() -> ScriptEngine {
        let (engine, _rx) = ScriptEngine::new();
        let wb = Workbook::from_cells(
            "Sheet1",
            vec![
                (0, 0, "name".into()),
                (0, 1, "qty".into()),
                (1, 0, "apple".into()),
                (1, 1, "3".into()),
                (2, 0, "pear".into()),
                (2, 1, "=B2*2".into()),
            ],
        );
        engine.set_snapshot(EditorSnapshot {
            name: "fruit.csv".into(),
            grid: Some(GridSnapshot {
                cursor: (1, 1),
                selection: (1, 0, 2, 1),
                rows: 3,
                cols: 2,
                value: "3".into(),
                header: true,
                header_names: vec!["name".into(), "qty".into()],
                col_types: vec!["text".into(), "int".into()],
                frozen_rows: 1,
                zoom: 125.0,
                formula: Some("=B2*2".into()),
                cells: Some(Arc::new(wb.cells_snapshot(0))),
                filter: Some(Arc::new(crate::grid::view::Only {
                    shown: vec![0, 2],
                    end: 3,
                })),
                visible_rows: 2,
                sheets: vec!["Sheet1".into(), "Costs".into()],
                sheet: Some("Sheet1".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        engine
    }

    fn val(engine: &ScriptEngine, src: &str) -> String {
        engine
            .eval(src)
            .unwrap_or_else(|e| panic!("{src}: {e}"))
            .value
            .unwrap_or_default()
    }

    /// The grid ops `src` queues.
    fn ops(engine: &ScriptEngine, src: &str) -> Vec<GridOp> {
        engine
            .eval(src)
            .unwrap_or_else(|e| panic!("{src}: {e}"))
            .commands
            .into_iter()
            .filter_map(|c| match c {
                EditorCommand::GridOp(op) => Some(op),
                _ => None,
            })
            .collect()
    }

    fn one(engine: &ScriptEngine, src: &str) -> GridOp {
        match ops(engine, src).as_slice() {
            [op] => op.clone(),
            other => panic!("{src}: expected one op, got {other:?}"),
        }
    }

    fn option(engine: &ScriptEngine, src: &str) -> GridOption {
        match engine.eval(src).unwrap().commands.as_slice() {
            [EditorCommand::GridOption(o)] => o.clone(),
            other => panic!("{src}: expected one option, got {other:?}"),
        }
    }

    #[test]
    fn reads_come_from_the_published_snapshot() {
        let e = grid_engine();
        for (src, want) in [
            ("(grid-buffer?)", "#true"),
            ("(equal? (grid-cursor) '(1 1))", "#true"),
            ("(equal? (grid-selection) '(1 0 2 1))", "#true"),
            ("(equal? (grid-dimensions) '(3 2))", "#true"),
            ("(grid-current-value)", "\"3\""),
            ("(grid-header?)", "#true"),
            ("(equal? (grid-header-names) '(\"name\" \"qty\"))", "#true"),
            ("(equal? (grid-sheets) '(\"Sheet1\" \"Costs\"))", "#true"),
            ("(grid-current-sheet)", "\"Sheet1\""),
            ("(grid-frozen-rows)", "1"),
            ("(grid-frozen-columns)", "0"),
            ("(grid-zoom)", "125"),
            ("(grid-editing?)", "#false"),
            ("(grid-formula)", "\"=B2*2\""),
            ("(grid-filtered?)", "#true"),
            ("(grid-visible-row-count)", "2"),
            // By index, letter string or symbol; past the used columns a
            // column is text.
            ("(grid-column-type 1)", "\"int\""),
            ("(grid-column-type \"B\")", "\"int\""),
            ("(grid-column-type 'A)", "\"text\""),
            ("(grid-column-type 9)", "\"text\""),
            ("(grid-column-type -1)", "\"\""),
        ] {
            assert!(val(&e, src).starts_with(want), "{src}: {}", val(&e, src));
        }
    }

    #[test]
    fn reads_without_a_grid_fall_back_to_empty_values() {
        let (e, _rx) = ScriptEngine::new();
        for (src, want) in [
            ("(grid-buffer?)", "#false"),
            ("(null? (grid-cursor))", "#true"),
            ("(null? (grid-dimensions))", "#true"),
            ("(grid-current-value)", "\"\""),
            ("(grid-zoom)", "100"),
            ("(grid-formula)", "#false"),
            ("(grid-column-type 0)", "\"\""),
            ("(grid-row-visible? 0)", "#false"),
        ] {
            assert!(val(&e, src).starts_with(want), "{src}: {}", val(&e, src));
        }
        let err = e
            .eval("(grid-cell 0 0)")
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("not a grid"), "{err}");
    }

    #[test]
    fn row_visibility_follows_the_filter() {
        let e = grid_engine();
        // Rows below `end` show only when listed; rows past it always show.
        assert_eq!(val(&e, "(grid-row-visible? 0)"), "#true");
        assert_eq!(val(&e, "(grid-row-visible? 1)"), "#false");
        assert_eq!(val(&e, "(grid-row-visible? 2)"), "#true");
        assert_eq!(val(&e, "(grid-row-visible? 7)"), "#true");
        assert_eq!(val(&e, "(grid-row-visible? -1)"), "#false");
    }

    #[test]
    fn synchronous_cell_reads() {
        let e = grid_engine();
        assert_eq!(val(&e, "(grid-cell 1 0)"), "\"apple\"");
        assert_eq!(val(&e, "(grid-cell 1 \"B\")"), "\"3\"");
        // `from_cells` stores "=B2*2" as text, which reads back quoted so
        // writing it back keeps it text rather than making it a formula.
        assert_eq!(val(&e, "(grid-cell 2 1)"), "\"'=B2*2\"");
        assert!(e.eval("(grid-cell -1 0)").is_err());
        // Column values skip the header row.
        assert_eq!(
            val(&e, "(equal? (grid-column-values 'A) '(\"apple\" \"pear\"))"),
            "#true"
        );
        assert_eq!(
            val(&e, "(equal? (grid-row-values 0) '(\"name\" \"qty\"))"),
            "#true"
        );
        assert!(e.eval("(grid-row-values \"x\")").is_err());
        assert!(e.eval("(grid-column-values #f)").is_err());
    }

    #[test]
    fn synchronous_reads_need_a_cell_copy() {
        let (e, _rx) = ScriptEngine::new();
        e.set_snapshot(EditorSnapshot {
            grid: Some(GridSnapshot::default()),
            ..Default::default()
        });
        let err = e
            .eval("(grid-cell 0 0)")
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("grid-read-range"), "{err}");
    }

    #[test]
    fn set_cells_queues_one_edit_and_flags_bad_items() {
        let e = grid_engine();
        match one(&e, "(grid-set-cell 4 \"C\" 2.5)") {
            GridOp::SetCells(cells) => {
                assert_eq!(cells, [(Some(4), Some(2), "2.5".to_string())]);
            }
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell 0 0 #t)") {
            GridOp::SetCells(cells) => assert_eq!(cells, [(Some(0), Some(0), "TRUE".into())]),
            other => panic!("{other:?}"),
        }
        // A value no cell can hold is an invalid position, reported later.
        match one(&e, "(grid-set-cell 0 0 '(1))") {
            GridOp::SetCells(cells) => assert_eq!(cells, [(None, None, String::new())]),
            other => panic!("{other:?}"),
        }
        match one(
            &e,
            "(grid-set-cells '((0 0 \"a\") (1 B 7) (2) (-1 0 \"x\")))",
        ) {
            GridOp::SetCells(cells) => assert_eq!(
                cells,
                [
                    (Some(0), Some(0), "a".to_string()),
                    (Some(1), Some(1), "7".to_string()),
                    (None, None, String::new()),
                    (None, Some(0), "x".to_string()),
                ]
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn structure_ops_take_rows_and_columns_by_index_or_name() {
        let e = grid_engine();
        assert!(matches!(
            one(&e, "(grid-insert-rows 2 3)"),
            GridOp::InsertRows { at: Some(2), n: 3 }
        ));
        assert!(matches!(
            one(&e, "(grid-delete-rows -1 1)"),
            GridOp::DeleteRows { at: None, n: 1 }
        ));
        assert!(matches!(
            one(&e, "(grid-insert-columns \"AA\" 1)"),
            GridOp::InsertCols { at: Some(26), n: 1 }
        ));
        assert!(matches!(
            one(&e, "(grid-delete-columns 'b 2)"),
            GridOp::DeleteCols { at: Some(1), n: 2 }
        ));
        // A negative count doesn't type-check.
        assert!(e.eval("(grid-insert-rows 0 -1)").is_err());
    }

    #[test]
    fn sort_kinds() {
        let e = grid_engine();
        assert!(matches!(
            one(&e, "(grid-sort 1 #t)"),
            GridOp::Sort {
                col: Some(1),
                descending: true,
                kind: SortKind::Auto
            }
        ));
        for (name, want) in [
            ("'numeric", SortKind::Numeric),
            ("\"number\"", SortKind::Numeric),
            ("'alpha", SortKind::Alpha),
            ("'text", SortKind::Alpha),
            ("'date", SortKind::Time),
            ("\"\"", SortKind::Auto),
        ] {
            match one(&e, &format!("(grid-sort-as 'A #f {name})")) {
                GridOp::Sort { kind, .. } => assert_eq!(kind, want, "{name}"),
                other => panic!("{other:?}"),
            }
        }
        let err = e
            .eval("(grid-sort-as 0 #f 'random)")
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("grid-sort-as"), "{err}");
    }

    #[test]
    fn remove_duplicates_accepts_lists_strings_and_false() {
        let e = grid_engine();
        let cols = |src: &str| match one(&e, src) {
            GridOp::RemoveDuplicates(c) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(cols("(grid-remove-duplicates-impl #f)"), None);
        assert_eq!(cols("(grid-remove-duplicates-impl '())"), None);
        assert_eq!(
            cols("(grid-remove-duplicates-impl \"email, name,\")"),
            Some(vec![
                ColName::Name("email".into()),
                ColName::Name("name".into())
            ])
        );
        assert_eq!(
            cols("(grid-remove-duplicates-impl '(0 \"B\" qty))"),
            Some(vec![
                ColName::Index(0),
                ColName::Name("B".into()),
                ColName::Name("qty".into())
            ])
        );
        let err = e
            .eval("(grid-remove-duplicates-impl '(1.5))")
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("not a column"), "{err}");
    }

    #[test]
    fn view_ops() {
        let e = grid_engine();
        assert!(matches!(
            one(&e, "(grid-move-to 3 'C)"),
            GridOp::MoveTo {
                row: Some(3),
                col: Some(2)
            }
        ));
        assert!(matches!(
            one(&e, "(grid-select-range 0 0 2 \"B\")"),
            GridOp::Select {
                r0: Some(0),
                c0: Some(0),
                r1: Some(2),
                c1: Some(1)
            }
        ));
        match one(&e, "(grid-set-column-width 0 120)") {
            GridOp::ColumnWidth { col: Some(0), px } => assert_eq!(px, 120.0),
            other => panic!("{other:?}"),
        }
        // A width that isn't a number arrives as NaN, which the grid reports.
        match one(&e, "(grid-set-row-height 1 \"tall\")") {
            GridOp::RowHeight { row: Some(1), px } => assert!(px.is_nan()),
            other => panic!("{other:?}"),
        }
        assert!(matches!(one(&e, "(grid-freeze-rows 2)"), GridOp::Freeze(2)));
        assert!(matches!(
            one(&e, "(grid-freeze-columns 1)"),
            GridOp::FreezeCols(1)
        ));
        assert!(matches!(
            one(&e, "(grid-set-header #f)"),
            GridOp::SetHeader(false)
        ));
        match one(&e, "(grid-set-zoom 150)") {
            GridOp::Zoom(z) => assert_eq!(z, 150.0),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn styling_ops() {
        let e = grid_engine();
        match one(&e, "(grid-highlight-rule 'B '> 2 'warning)") {
            GridOp::HighlightRule {
                col,
                op,
                value,
                face,
                row,
            } => {
                assert_eq!(
                    (col, op.as_str(), value.as_str(), face.as_str(), row),
                    (Some(1), ">", "2", "warning", false)
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            one(&e, "(grid-row-highlight-rule 0 \"=\" \"x\" 'error)"),
            GridOp::HighlightRule { row: true, .. }
        ));
        match one(&e, "(grid-stripe-rows #t)") {
            GridOp::Stripe(face) => assert_eq!(face.as_deref(), Some("grid-stripe")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            one(&e, "(grid-stripe-rows #f)"),
            GridOp::Stripe(None)
        ));
        match one(&e, "(grid-stripe-rows 'zebra)") {
            GridOp::Stripe(face) => assert_eq!(face.as_deref(), Some("zebra")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            one(&e, "(grid-set-column-hidden 'C #t)"),
            GridOp::HideColumn {
                col: Some(2),
                hidden: true
            }
        ));
        assert!(matches!(
            one(&e, "(grid-clear-styles)"),
            GridOp::ClearStyles
        ));
    }

    #[test]
    fn cell_format_ops_set_only_their_own_field() {
        let e = grid_engine();
        match one(&e, "(grid-set-cell-bold 1 1 #t)") {
            GridOp::CellFormat {
                bold,
                text,
                fill,
                num,
                wrap,
                ..
            } => assert_eq!(
                (bold, text, fill, num, wrap),
                (Some(true), None, None, None, None)
            ),
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell-wrap 0 0 #f)") {
            GridOp::CellFormat { bold, wrap, .. } => assert_eq!((bold, wrap), (None, Some(false))),
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell-text-color 0 0 'red)") {
            GridOp::CellFormat {
                text,
                fill,
                bad_color,
                ..
            } => {
                assert!(matches!(text, Some(Some(_))), "{text:?}");
                assert_eq!((fill, bad_color), (None, None));
            }
            other => panic!("{other:?}"),
        }
        // #f / 'none removes a color; an unknown name is passed on to report.
        match one(&e, "(grid-set-cell-fill-color 0 0 #f)") {
            GridOp::CellFormat {
                fill, bad_color, ..
            } => assert_eq!((fill, bad_color), (Some(None), None)),
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell-fill-color 0 0 'none)") {
            GridOp::CellFormat { fill, .. } => assert_eq!(fill, Some(None)),
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell-fill-color 0 0 'mauve)") {
            GridOp::CellFormat {
                fill, bad_color, ..
            } => assert_eq!((fill, bad_color.as_deref()), (Some(None), Some("mauve"))),
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-set-cell-number-format 2 'B \"#,##0.0\")") {
            GridOp::CellFormat { row, col, num, .. } => assert_eq!(
                (row, col, num.as_deref()),
                (Some(2), Some(1), Some("#,##0.0"))
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sheet_ops() {
        let e = grid_engine();
        assert!(matches!(
            one(&e, "(grid-open-sheet \"Costs\")"),
            GridOp::OpenSheet(n) if n == "Costs"
        ));
        assert!(matches!(
            one(&e, "(grid-add-sheet-impl \"\")"),
            GridOp::AddSheet(n) if n.is_empty()
        ));
        assert!(matches!(
            one(&e, "(grid-rename-sheet-impl \"Costs\" \"Q1\")"),
            GridOp::RenameSheet { from, to } if from == "Costs" && to == "Q1"
        ));
        assert!(matches!(
            one(&e, "(grid-delete-sheet-impl \"Costs\")"),
            GridOp::DeleteSheet(n) if n == "Costs"
        ));
        assert!(matches!(
            one(&e, "(grid-move-sheet-impl -1)"),
            GridOp::MoveSheet(-1)
        ));
    }

    #[test]
    fn filter_and_choices() {
        let e = grid_engine();
        match one(&e, "(grid-filter-rows 'B '>= 2.5)") {
            GridOp::Filter { col, op, value } => {
                assert_eq!((col, op.as_str(), value.as_str()), (Some(1), ">=", "2.5"));
            }
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-column-choices 0 '(\"a\" \"b\"))") {
            GridOp::Choices { col, values } => {
                assert_eq!((col, values), (Some(0), vec!["a".into(), "b".into()]));
            }
            other => panic!("{other:?}"),
        }
        match one(&e, "(grid-read-range \"A1:B2\" 'on-cells)") {
            GridOp::ReadRange { range, callback } => {
                assert_eq!((range.as_str(), callback.as_str()), ("A1:B2", "on-cells"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn replace_matches_lists_changes_in_visible_rows() {
        let e = grid_engine();
        // Row 1 is hidden by the filter, so only row 2's "pear" matches.
        assert_eq!(
            val(
                &e,
                "(equal? (grid-replace-matches \"p\" \"P\" 'literal '(0 0 9 9)) \
                 '((2 0 \"pear\" \"Pear\")))"
            ),
            "#true"
        );
        // Nothing to change is an empty list, not an error.
        assert_eq!(
            val(
                &e,
                "(grid-replace-matches \"zzz\" \"y\" 'literal '(0 0 2 1))"
            ),
            "()"
        );
        // Errors come back as a message string.
        for (src, msg) in [
            (
                "(grid-replace-matches \"a\" \"b\" 'fuzzy '(0 0 1 1))",
                "mode",
            ),
            (
                "(grid-replace-matches \"a\" \"b\" 'literal '(0 0))",
                "range",
            ),
            ("(grid-replace-matches \"(\" \"b\" 'regexp '(0 0 1 1))", ""),
        ] {
            let v = val(&e, &format!("(string? {src})"));
            assert_eq!(v, "#true", "{src}");
            assert!(val(&e, src).contains(msg), "{src}");
        }
    }

    #[test]
    fn editor_wide_options() {
        let e = grid_engine();
        assert!(matches!(
            option(&e, "(grid-auto-header 'detect)"),
            GridOption::AutoHeader(None)
        ));
        assert!(matches!(
            option(&e, "(grid-auto-header #t)"),
            GridOption::AutoHeader(Some(true))
        ));
        assert!(matches!(
            option(&e, "(grid-default-column-width 90)"),
            GridOption::DefaultColumnWidth(w) if w == 90.0
        ));
        assert!(matches!(
            option(&e, "(grid-max-autofit-width 'wide)"),
            GridOption::MaxAutofitWidth(w) if w.is_nan()
        ));
        assert!(matches!(
            option(&e, "(grid-function-timeout 2)"),
            GridOption::FunctionTimeout(s) if s == 2.0
        ));
        assert!(matches!(
            option(&e, "(grid-truncate-indicator \"…\")"),
            GridOption::TruncateIndicator(s) if s == "…"
        ));
    }

    #[test]
    fn editing_section_and_function_registration() {
        let e = grid_engine();
        match e
            .eval("(grid-extensions '(\"csv\" \"tsv\"))")
            .unwrap()
            .commands
            .as_slice()
        {
            [EditorCommand::GridExtensions(exts)] => assert_eq!(exts, &["csv", "tsv"]),
            other => panic!("{other:?}"),
        }
        match e
            .eval("(grid-goto-address \"B2:D9\")")
            .unwrap()
            .commands
            .as_slice()
        {
            [EditorCommand::GridGotoAddress(a)] => assert_eq!(a, "B2:D9"),
            other => panic!("{other:?}"),
        }
        match e
            .eval("(grid-register-function \"helper\" \"twice\" '(define (twice x) (* 2 x)))")
            .unwrap()
            .commands
            .as_slice()
        {
            [
                EditorCommand::GridRegisterFunction {
                    name,
                    source,
                    helper,
                },
            ] => {
                assert_eq!(name, "twice");
                assert!(*helper);
                assert!(source.contains("twice"), "{source}");
            }
            other => panic!("{other:?}"),
        }
    }
}
