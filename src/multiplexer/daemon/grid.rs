//! Headless spreadsheet (`HeadlessGrid`) workbook state for [`super::SessionCore`].

use std::collections::HashMap;
use std::path::Path;

use crate::multiplexer::grid_wire::{build_grid_viewport, wire_grid_cell};
use crate::multiplexer::protocol::{GridMeta, GridSheetMeta, GridViewportData, WireGridCell};

/// One sheet inside a headless spreadsheet buffer (`crates/sheets`).
pub struct HeadlessGridSheet {
    pub wb: sheets::Workbook,
    pub formulas: sheets::FormulaEngine,
    pub formats: sheets::CellFormats,
}

/// Multi-sheet headless spreadsheet model (`.csv`, `.tsv`, `.tab`, `.psv`, `.xlsx`).
pub struct HeadlessGrid {
    pub sheets: Vec<HeadlessGridSheet>,
    pub active_sheet: usize,
    pub is_xlsx: bool,
    pub date1904: bool,
    pub lossy_reasons: Vec<String>,
    pub other_values: HashMap<String, sheets::SheetValues>,
}

impl HeadlessGrid {
    pub(super) fn from_csv(bytes: &[u8], ext: &str) -> Self {
        let wb = sheets::open_csv_with_hint(bytes, Some(ext));
        let mut formulas = sheets::FormulaEngine::new();
        let src = sheets::WorkbookSource::new(&wb, 0);
        formulas.rebuild(&src);
        formulas.recalc(&src, None);
        Self {
            sheets: vec![HeadlessGridSheet {
                wb,
                formulas,
                formats: sheets::CellFormats::default(),
            }],
            active_sheet: 0,
            is_xlsx: false,
            date1904: false,
            lossy_reasons: Vec::new(),
            other_values: HashMap::new(),
        }
    }

    pub(super) fn from_xlsx(bytes: &[u8]) -> Result<Self, String> {
        let book = sheets::read_xlsx(bytes).map_err(|e| format!("read xlsx: {e}"))?;
        let mut sheet_list = Vec::with_capacity(book.sheets.len());
        let mut other_values: HashMap<String, sheets::SheetValues> = HashMap::new();

        for xs in &book.sheets {
            let mut cells: Vec<(usize, usize, String)> = Vec::with_capacity(xs.cells.len());
            let mut formats = sheets::CellFormats::default();
            let mut cached_triples: Vec<(usize, usize, sheets::Value)> = Vec::new();

            for c in &xs.cells {
                let stored = match &c.formula {
                    Some(sheets::XFormula::Normal(f))
                    | Some(sheets::XFormula::Array { text: f, .. })
                    | Some(sheets::XFormula::Dynamic { text: f, .. }) => {
                        sheets::formula::engine::store_formula(&format!("={f}"))
                    }
                    Some(sheets::XFormula::SharedMaster { text, .. }) => {
                        sheets::formula::engine::store_formula(&format!("={text}"))
                    }
                    _ => match &c.value {
                        sheets::XValue::Number(n) => n.to_string(),
                        sheets::XValue::Text(s) => s.clone(),
                        sheets::XValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
                        sheets::XValue::Error(e) => e.clone(),
                        sheets::XValue::Empty => String::new(),
                    },
                };
                if !stored.is_empty() {
                    cells.push((c.row, c.col, stored));
                }
                match &c.value {
                    sheets::XValue::Number(n) => {
                        cached_triples.push((c.row, c.col, sheets::Value::Number(*n)));
                    }
                    sheets::XValue::Text(s) => {
                        cached_triples.push((c.row, c.col, sheets::Value::Text(s.clone().into())));
                    }
                    sheets::XValue::Bool(b) => {
                        cached_triples.push((c.row, c.col, sheets::Value::Bool(*b)));
                    }
                    _ => {}
                }
                if let Some(style) = book.styles.get(c.style) {
                    let fmt = sheets::grid::cellfmt::CellFmt {
                        bold: style.bold,
                        wrap: style.wrap,
                        text: style.color.and_then(sheets::grid::cellfmt::argb_index),
                        fill: style.fill.and_then(sheets::grid::cellfmt::argb_index),
                        num: style
                            .num_fmt
                            .as_deref()
                            .and_then(sheets::grid::cellfmt::NumCode::intern),
                    };
                    if fmt != sheets::grid::cellfmt::CellFmt::default() {
                        formats.set(c.row, c.col, fmt);
                    }
                }
            }
            let wb = sheets::Workbook::from_cells(&xs.name, cells);
            other_values.insert(
                xs.name.to_ascii_lowercase(),
                sheets::SheetValues::from_cells(cached_triples),
            );
            sheet_list.push(HeadlessGridSheet {
                wb,
                formulas: sheets::FormulaEngine::new(),
                formats,
            });
        }
        if sheet_list.is_empty() {
            sheet_list.push(HeadlessGridSheet {
                wb: sheets::Workbook::from_cells("Sheet1", Vec::new()),
                formulas: sheets::FormulaEngine::new(),
                formats: sheets::CellFormats::default(),
            });
        }
        let mut grid = Self {
            sheets: sheet_list,
            active_sheet: 0,
            is_xlsx: true,
            date1904: book.date1904,
            lossy_reasons: book.not_preserved,
            other_values,
        };
        grid.rebuild_all_formulas();
        Ok(grid)
    }

    pub(super) fn rebuild_all_formulas(&mut self) {
        let others = self.other_values.clone();
        for s in &mut self.sheets {
            let src = sheets::WorkbookSource::with_other_sheets(&s.wb, 0, &others);
            s.formulas.rebuild(&src);
            s.formulas.recalc(&src, None);
        }
    }

    pub(super) fn recalc_sheet(
        &mut self,
        idx: usize,
        changed: &[(usize, usize)],
        structural: bool,
    ) {
        let Some(s) = self.sheets.get_mut(idx) else {
            return;
        };
        let src = sheets::WorkbookSource::with_other_sheets(&s.wb, 0, &self.other_values);
        if structural {
            s.formulas.rebuild(&src);
        } else if !changed.is_empty() {
            s.formulas.cells_changed(&src, changed);
        }
        s.formulas.recalc(&src, None);
    }

    pub(super) fn meta(&self, modified: bool, read_only: bool) -> GridMeta {
        let sheets = self
            .sheets
            .iter()
            .map(|s| GridSheetMeta {
                name: s.wb.sheet(0).name.clone(),
                rows: s.wb.used_rows(0),
                cols: s.wb.used_cols(0),
                frozen_rows: 0,
                frozen_cols: 0,
                col_widths: HashMap::new(),
            })
            .collect();
        GridMeta {
            active_sheet: self.active_sheet,
            sheets,
            modified,
            read_only,
        }
    }

    pub(super) fn wire_cell(&self, sheet: usize, row: usize, col: usize) -> WireGridCell {
        let s = &self.sheets[sheet];
        wire_grid_cell(&s.wb, &s.formulas, &s.formats, 0, row, col)
    }

    pub(super) fn viewport_data(
        &self,
        sheet: usize,
        row_start: usize,
        row_end: usize,
        col_start: usize,
        col_end: usize,
    ) -> GridViewportData {
        let sheet = sheet.min(self.sheets.len().saturating_sub(1));
        let s = &self.sheets[sheet];
        build_grid_viewport(
            &s.wb,
            &s.formulas,
            &s.formats,
            sheet,
            0,
            row_start,
            row_end,
            col_start,
            col_end,
        )
    }

    pub(super) fn to_save_bytes(&self) -> Result<Vec<u8>, String> {
        if !self.is_xlsx {
            let s = &self.sheets[0];
            if let Some(bad) = sheets::grid::write::unencodable(&s.wb, s.wb.dialect()) {
                return Err(format!("CSV cell contains unencodable character: {bad}"));
            }
            return Ok(sheets::grid::write::to_bytes(&s.wb));
        }
        if !self.lossy_reasons.is_empty() {
            return Err(format!(
                "refusing to overwrite xlsx with unsupported features: {}",
                self.lossy_reasons.join(", ")
            ));
        }
        struct OwnedCell {
            row: usize,
            col: usize,
            value: sheets::XValue,
            formula: Option<String>,
            style: Option<sheets::XStyle>,
        }
        let mut owned_sheets: Vec<(String, Vec<OwnedCell>)> = Vec::with_capacity(self.sheets.len());
        for s in &self.sheets {
            let name = s.wb.sheet(0).name.clone();
            let used_r = s.wb.used_rows(0);
            let used_c = s.wb.used_cols(0);
            let mut wcells = Vec::new();
            for r in 0..used_r {
                for c in 0..used_c {
                    let stored = s.wb.cell(0, r, c);
                    let f = s.formats.get(r, c);
                    if stored.is_empty() && f == sheets::grid::cellfmt::CellFmt::default() {
                        continue;
                    }
                    let (formula, value) = if sheets::formula::engine::is_formula(stored) {
                        let shown = sheets::formula::engine::display_text(stored);
                        let ftext = shown.strip_prefix('=').unwrap_or(shown).to_string();
                        let val = match s.formulas.result(r, c) {
                            Some(sheets::Value::Number(n)) => sheets::XValue::Number(*n),
                            Some(sheets::Value::Bool(b)) => sheets::XValue::Bool(*b),
                            Some(sheets::Value::Text(t)) => sheets::XValue::Text(t.to_string()),
                            Some(sheets::Value::Error(e)) => sheets::XValue::Error(e.to_string()),
                            _ => sheets::XValue::Empty,
                        };
                        (Some(ftext), val)
                    } else if let Ok(n) = stored.parse::<f64>() {
                        (None, sheets::XValue::Number(n))
                    } else if stored.eq_ignore_ascii_case("true") {
                        (None, sheets::XValue::Bool(true))
                    } else if stored.eq_ignore_ascii_case("false") {
                        (None, sheets::XValue::Bool(false))
                    } else {
                        (None, sheets::XValue::Text(stored.to_string()))
                    };
                    let style =
                        (f != sheets::grid::cellfmt::CellFmt::default()).then(|| sheets::XStyle {
                            bold: f.bold,
                            wrap: f.wrap,
                            color: f
                                .text
                                .and_then(|i| sheets::grid::cellfmt::ARGB.get(i as usize).copied()),
                            fill: f
                                .fill
                                .and_then(|i| sheets::grid::cellfmt::ARGB.get(i as usize).copied()),
                            num_fmt: f.num.map(|n| n.code().to_string()),
                        });
                    wcells.push(OwnedCell {
                        row: r,
                        col: c,
                        value,
                        formula,
                        style,
                    });
                }
            }
            owned_sheets.push((name, wcells));
        }
        let empty_rows: &[sheets::XRow] = &[];
        let borrowed: Vec<(&str, Vec<sheets::WriteCell<'_>>, &[sheets::XRow])> = owned_sheets
            .iter()
            .map(|(name, cells)| {
                let wc = cells
                    .iter()
                    .map(|c| sheets::WriteCell {
                        row: c.row,
                        col: c.col,
                        value: &c.value,
                        formula: c.formula.as_deref(),
                        style: c.style.as_ref(),
                        array: None,
                    })
                    .collect();
                (name.as_str(), wc, empty_rows)
            })
            .collect();
        Ok(sheets::write_xlsx_book_rows(borrowed, self.date1904))
    }
}

pub(super) fn is_grid_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "csv" => Some("csv"),
        "tsv" => Some("tsv"),
        "tab" => Some("tab"),
        "psv" => Some("psv"),
        "xlsx" => Some("xlsx"),
        _ => None,
    }
}
