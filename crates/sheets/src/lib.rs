//! Pure-Rust spreadsheet data model, Excel formula engine, and `.xlsx` codec.
//!
//! `sheets` is a UI-free spreadsheet library organized into four cohesive
//! modules:
//!
//! - [`a1`]: A1 reference notation (`C7`, `$B$3`, column letters, Excel limits).
//! - [`grid`]: Column-major delimited-text [`Workbook`] & [`Sheet`] storage
//!   with 8-byte packed cells, string interning, dialect sniffing, byte-exact
//!   round-trip saving, undo/redo, sorting, filtering, wrapping, cell
//!   formatting, export, and per-file layout [`Sidecar`] persistence.
//! - [`formula`]: Excel-compatible formula parser, AST, incremental
//!   dependency-graph [`FormulaEngine`] (with dynamic array spilling and cycle
//!   detection), decimal/date/text formatting, and built-in functions.
//! - [`xlsx`]: From-scratch Office Open XML (`.xlsx`) reader and writer built
//!   over pure-Rust ZIP/DEFLATE/XML, with lossless-vs-lossy preservation
//!   reporting via [`Book::not_preserved`].
//!
//! # Quick start
//!
//! ```rust
//! use sheets::formula::engine::store_formula;
//! use sheets::{FormulaEngine, Value, WorkbookSource, WriteCell, XValue};
//!
//! // 1. Load CSV/TSV bytes with automatic encoding + dialect sniffing:
//! let mut wb = sheets::open_csv(b"item,qty,price\napple,3,1.50\npear,2,2.25\n");
//! assert_eq!(wb.used_rows(0), 3);
//! assert_eq!(wb.cell(0, 1, 0), "apple");
//!
//! // 2. Add an Excel formula and evaluate it incrementally:
//! wb.set_cell(0, 1, 3, &store_formula("=B2*C2"));
//! let mut engine = FormulaEngine::new();
//! let src = WorkbookSource::new(&wb, 0);
//! engine.rebuild(&src);
//! engine.recalc(&src, None);
//! assert_eq!(engine.result(1, 3), Some(&Value::Number(4.5)));
//!
//! // 3. Write and read back a minimal `.xlsx` workbook:
//! let bytes = sheets::write_xlsx(
//!     "Summary",
//!     [
//!         WriteCell {
//!             row: 0,
//!             col: 0,
//!             value: &XValue::Text("Total".into()),
//!             formula: None,
//!             array: None,
//!             style: None,
//!         },
//!         WriteCell {
//!             row: 0,
//!             col: 1,
//!             value: &XValue::Number(4.5),
//!             formula: Some("1.5*3"),
//!             array: None,
//!             style: None,
//!         },
//!     ],
//!     false,
//! );
//! let book = sheets::read_xlsx(&bytes).unwrap();
//! assert_eq!(book.sheets[0].name, "Summary");
//! assert!(book.not_preserved.is_empty());
//! ```

pub mod a1;
pub mod formula;
pub mod grid;
pub mod xlsx;

use std::collections::HashMap;
use std::ops::Range;

// --- Ergonomic top-level re-exports ------------------------------------------

pub use a1::{MAX_COLS, MAX_ROWS, cell_name, col_name, parse_col_name, parse_ref};
pub use formula::engine::{
    Engine as FormulaEngine, ExternalArg, ExternalCall, SheetValues, Source,
};
pub use formula::value::{ErrorKind, Value};
pub use grid::cell::CellRef;
pub use grid::cellfmt::{CellFmt, CellFormats, NumCode};
pub use grid::dialect::Dialect;
pub use grid::infer::ColType;
pub use grid::model::{Change, Format, SortKind, Workbook};
pub use grid::parse::ParseError;
pub use grid::sheet::Sheet;
pub use grid::sidecar::Sidecar;
pub use xlsx::{Book, WriteCell, XCell, XFormula, XRow, XSheet, XStyle, XValue, XlsxError};

/// Common types and functions for working with `sheets` ergonomically.
pub mod prelude {
    pub use crate::a1::{cell_name, col_name, parse_col_name, parse_ref};
    pub use crate::formula::engine::{
        Engine as FormulaEngine, SheetValues, Source, display_text, is_formula, store_formula,
    };
    pub use crate::formula::value::{ErrorKind, Value};
    pub use crate::grid::cellfmt::{CellFmt, CellFormats, NumCode};
    pub use crate::grid::dialect::Dialect;
    pub use crate::grid::infer::ColType;
    pub use crate::grid::model::{SortKind, Workbook};
    pub use crate::grid::sidecar::Sidecar;
    pub use crate::xlsx::{Book, WriteCell, XCell, XFormula, XRow, XSheet, XStyle, XValue};
    pub use crate::{
        WorkbookSource, open_csv, open_csv_with_hint, read_xlsx, write_xlsx, write_xlsx_book,
        write_xlsx_book_rows,
    };
}

// --- High-level convenience entry points -------------------------------------

/// Load delimited text (CSV/TSV/PSV) bytes into a one-sheet [`Workbook`],
/// sniffing encoding, delimiter, quoting, and header row automatically.
pub fn open_csv(bytes: impl Into<Vec<u8>>) -> Workbook {
    open_csv_with_hint(bytes, None)
}

/// Like [`open_csv`], with an optional file extension hint (`"tsv"`, `"psv"`,
/// `"csv"`) that biases delimiter detection on ambiguous inputs.
pub fn open_csv_with_hint(bytes: impl Into<Vec<u8>>, ext_hint: Option<&str>) -> Workbook {
    // `parse_now` passes an uncancellable flag, so `ParseError::Cancelled` is unreachable.
    grid::parse::parse_now(bytes.into(), ext_hint)
        .expect("uncancelled CSV parse cannot return ParseError::Cancelled")
}

/// Parse an `.xlsx` file from its raw bytes into a [`Book`].
pub fn read_xlsx(bytes: &[u8]) -> Result<Book, XlsxError> {
    xlsx::read(bytes)
}

/// Serialize a single worksheet of [`WriteCell`]s into a minimal `.xlsx` file.
pub fn write_xlsx<'a>(
    sheet_name: &str,
    cells: impl IntoIterator<Item = WriteCell<'a>>,
    date1904: bool,
) -> Vec<u8> {
    xlsx::write(sheet_name, cells, date1904)
}

/// Serialize multiple worksheets into a minimal `.xlsx` file sharing one
/// stylesheet.
pub fn write_xlsx_book<'a, I>(sheets: Vec<(&str, I)>, date1904: bool) -> Vec<u8>
where
    I: IntoIterator<Item = WriteCell<'a>>,
{
    xlsx::write_book(sheets, date1904)
}

/// Like [`write_xlsx_book`], also writing per-sheet custom row heights.
pub fn write_xlsx_book_rows<'a, I>(sheets: Vec<(&str, I, &[XRow])>, date1904: bool) -> Vec<u8>
where
    I: IntoIterator<Item = WriteCell<'a>>,
{
    xlsx::write_book_rows(sheets, date1904)
}

// --- Workbook <-> FormulaEngine bridge ---------------------------------------

/// A [`formula::engine::Source`] adapter exposing one sheet of a [`Workbook`]
/// (and optionally cached values of sibling sheets for cross-sheet references
/// like `Costs!B2`) directly to [`FormulaEngine`].
pub struct WorkbookSource<'a> {
    workbook: &'a Workbook,
    sheet: usize,
    others: Option<&'a HashMap<String, SheetValues>>,
}

impl<'a> WorkbookSource<'a> {
    /// View sheet `sheet` of `workbook` as a formula [`Source`].
    pub fn new(workbook: &'a Workbook, sheet: usize) -> Self {
        Self {
            workbook,
            sheet,
            others: None,
        }
    }

    /// View sheet `sheet` of `workbook` with sibling sheet values (keyed by
    /// lower-case sheet name) available for cross-sheet references.
    pub fn with_other_sheets(
        workbook: &'a Workbook,
        sheet: usize,
        others: &'a HashMap<String, SheetValues>,
    ) -> Self {
        Self {
            workbook,
            sheet,
            others: Some(others),
        }
    }
}

impl Source for WorkbookSource<'_> {
    fn text(&self, row: usize, col: usize) -> &str {
        self.workbook.cell(self.sheet, row, col)
    }

    fn extent(&self) -> (usize, usize) {
        (
            self.workbook.used_rows(self.sheet),
            self.workbook.used_cols(self.sheet),
        )
    }

    fn for_each_in_column(&self, col: usize, rows: Range<usize>, f: &mut dyn FnMut(usize, &str)) {
        self.workbook
            .for_each_in_column(self.sheet, col, rows, |r, t| f(r, t));
    }

    fn sheet_name(&self) -> &str {
        &self.workbook.sheet(self.sheet).name
    }

    fn other_sheet(&self, name: &str) -> Option<&SheetValues> {
        self.others?.get(&name.to_lowercase())
    }
}
