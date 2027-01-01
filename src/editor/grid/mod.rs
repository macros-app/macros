//! Grid buffers for [`Editor`]: CSV/TSV files shown and edited as a
//! spreadsheet (see `docs/plans/grid-buffer.md`).
//!
//! A grid buffer is an ordinary [`Document`] in the buffer list — so the
//! buffer menu, perspectives, the mode line, `kill-buffer`, and session
//! restore treat it like any file — whose `grid` field carries the
//! [`Workbook`] (the data) and [`GridView`] (cursor, scroll, geometry). Its
//! rope stays empty; every place that writes a buffer to disk asks
//! [`Document::save_bytes`], which serializes the workbook for a grid.
//!
//! Keys: grid normal resolves against the Scheme keymaps in
//! `scheme/grid.scm`; cell insert is a small native line editor (see
//! [`Editor::key_grid`] and [`Editor::grid_action_key`]).

use gpui::{Pixels, Point, SharedString};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

pub(super) mod cursors;
pub(super) mod element;
pub(super) mod formula;
mod input;
mod io;
pub(super) mod ops;
mod script;
pub(super) mod worksheets;
pub(super) mod wrap;
pub(super) mod xlsx;

use super::*;
use input::line_kind;
use sheets::formula::refs::Axis;
use sheets::grid::cellfmt::{self, CellFmt, CellFormats};
use sheets::grid::cmd::{Dir, GridCmd};
use sheets::grid::infer::ColType;
use sheets::grid::model::{CellsSnapshot, Change, Workbook};
use sheets::grid::scrollbar::{self, ScrollBar};
use sheets::grid::sidecar::Sidecar;
use sheets::grid::style::RuleTest;
use sheets::grid::view::{
    self, CellEdit, CellRange, GridView, Pos, SelKind, Spread, cell_name, range_name,
};

/// The grid has a single sheet until `.xlsx` support lands.
pub(super) const SHEET: usize = 0;

/// Files at most this big parse on the UI thread in one go; bigger ones show
/// their first rows at once and finish loading in the background.
const SYNC_PARSE_LIMIT: usize = 2 * 1024 * 1024;
/// Rows parsed up front for the instant first paint of a large file.
const PREFIX_ROWS: usize = 200;
/// Files over this ask before opening as a grid.
const LARGE_FILE: u64 = 1024 * 1024 * 1024;
/// Width of the formula bar's name box, in screen px.
pub(super) const NAME_BOX_WIDTH: f32 = 200.0;
/// Height of the formula bar, in screen px (not zoomed — it's chrome).
pub(super) const BAR_HEIGHT: f32 = 26.0;
/// Half-width of the grabbable band on a header border.
const BORDER_GRAB: f32 = 3.0;
/// Rows sampled by the quick auto-fit (visible rows are always included).
const AUTOFIT_SAMPLE: usize = 1000;
/// Grids up to this many cells publish a copy for Scheme's synchronous
/// `grid-cell` reads (re-copied only after an edit).
const SYNC_READ_CELLS: usize = 1_000_000;

/// Workbook replacements (load, revert) get a fresh epoch so caches keyed by
/// the workbook's generation counters never confuse the new one with the old.
fn next_epoch() -> u64 {
    static EPOCH: AtomicU64 = AtomicU64::new(1);
    EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// Editor-wide grid settings (see [`sheets::grid::cmd::GridOption`]).
#[derive(Debug, Clone)]
pub(super) struct GridOptions {
    pub default_col_width: f64,
    pub max_autofit_width: f64,
    pub auto_header: Option<bool>,
    pub truncate_indicator: String,
}

impl Default for GridOptions {
    fn default() -> Self {
        Self {
            default_col_width: view::DEFAULT_COL_WIDTH,
            max_autofit_width: 2000.0,
            auto_header: None,
            truncate_indicator: String::new(),
        }
    }
}

/// Editor-wide grid state (one per editor, not per grid buffer).
pub(super) struct GridUi {
    /// File extensions that open as a grid (`grid-extensions`, lower case).
    pub extensions: Vec<String>,
    /// Painted geometry per grid pane (set by `GridElement` each frame).
    pub geom: HashMap<usize, GridGeom>,
    /// A mouse drag (selection, header resize or scrollbar) on a grid pane.
    pub drag: Option<GridDrag>,
    /// The scrollbar under the pointer (pane and axis), drawn highlighted.
    pub bar_hover: Option<(usize, Axis)>,
    /// The echo the grid last showed (formula-bar fallback), so it only
    /// replaces its own text, never someone else's message.
    pub echo: Option<SharedString>,
    /// Editor-wide grid settings (`grid-default-column-width`, …).
    pub opts: GridOptions,
    /// An open `ge` popup.
    pub cell_popup: Option<CellPopup>,
    /// A background slice loop is finishing a large recalculation.
    pub recalc_scheduled: bool,
    /// The formulas of the last grid copy (see `FormulaClip`).
    pub formula_clip: Option<formula::FormulaClip>,
    /// Where the grid's function-name dropdown was painted (for clicks).
    pub completion_hit: Option<PopupHit>,
    /// A timer chain is scrolling the formula bar under a text drag held
    /// past its edge.
    pub bar_autoscroll: bool,
}

impl Default for GridUi {
    fn default() -> Self {
        Self {
            extensions: ["csv", "tsv", "tab", "psv", "xlsx"]
                .map(String::from)
                .to_vec(),
            geom: HashMap::new(),
            drag: None,
            bar_hover: None,
            echo: None,
            opts: GridOptions::default(),
            cell_popup: None,
            recalc_scheduled: false,
            formula_clip: None,
            completion_hit: None,
            bar_autoscroll: false,
        }
    }
}

/// An open `ge` popup: a text buffer editing one grid cell.
#[derive(Debug, Clone)]
pub(super) struct CellPopup {
    /// The popup buffer (`*cell C7*`).
    pub buffer: String,
    /// The grid buffer the cell belongs to.
    pub grid: String,
    pub row: usize,
    pub col: usize,
}

/// One stage of a row filter. Filters stack: each keeps only rows the ones
/// before it kept.
#[derive(Debug, Clone)]
pub(super) enum RowFilter {
    /// Rows whose `col` value passes `test`.
    Test {
        col: usize,
        test: RuleTest,
        label: String,
    },
    /// Exactly these rows (`C-x n n`). Positional, so it can't follow rows
    /// that move: a structural change drops it.
    Rows { rows: Vec<usize>, label: String },
}

impl RowFilter {
    fn label(&self) -> &str {
        match self {
            RowFilter::Test { label, .. } | RowFilter::Rows { label, .. } => label,
        }
    }
}

/// Cursor, anchor and selection kind: what `grid-selection-changed-hook`
/// compares to decide whether to fire.
type SelState = (Pos, Option<Pos>, SelKind);
/// A cached cell copy and the `(epoch, generation)` it was made at.
type PublishedCells = Option<((u64, u64), Arc<CellsSnapshot>)>;

/// The paste `M-y` may replace.
#[derive(Debug, Clone)]
pub(super) struct YankState {
    /// Kill-ring index that was pasted.
    pub index: usize,
    /// Grid history depth right after the paste.
    pub depth: usize,
    /// Cursor and anchor before the paste.
    pub cursor: Pos,
    pub anchor: Option<Pos>,
    /// How it pasted (`M-y` pastes the older kill the same way).
    pub mode: PasteMode,
}

/// What a paste takes from a grid copy (Excel's Paste Special).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum PasteMode {
    /// Formulas (references moved by the paste offset) and values.
    #[default]
    All,
    /// The copied cells' results as plain values; never a formula.
    Values,
    /// Only the copied cells' hand-set formatting.
    Formats,
    /// Rows become columns; formulas move with their cells.
    Transpose,
}

/// One changed cell: `(row, col, old, new)`.
type CellChange = (usize, usize, String, String);

/// One step of the grid's undo history. Data edits are delegated to the
/// workbook's own undo stack; what lives only in the grid (formatting set by
/// hand, column and row sizes, hidden columns) is recorded here.
#[derive(Debug, Clone)]
enum Hist {
    /// `steps` workbook undo steps, with the grid's [`Layout`] before and
    /// after when the edit moved it (a sort, inserted rows, a moved column).
    Model {
        steps: usize,
        layout: Option<Box<(Layout, Layout)>>,
    },
    /// Formatting set by hand: `(cell, before, after)` per cell.
    Format(Vec<(Pos, CellFmt, CellFmt)>),
    /// A column's width or a row's height set.
    Resize {
        axis: Axis,
        idx: usize,
        old: f64,
        new: f64,
    },
    /// Columns hidden (`hidden`) or shown.
    Hide { cols: Vec<usize>, hidden: bool },
    /// A sheet added, renamed, deleted or moved: replayed by the editor
    /// across the workbook (see `worksheets.rs`).
    Sheet(worksheets::SheetStep),
    /// Everything one Scheme command (or one native command made of
    /// several edits) did: undone last-first, as one step.
    Group(Vec<Hist>),
}

/// A grid's undo history. Data edits are delegated to the workbook's own
/// undo stack (see [`Hist::Model`]); this orders them with the grid-only
/// steps and groups the edits of one command into one step.
#[derive(Debug)]
pub(super) struct History {
    undo: Vec<Hist>,
    redo: Vec<Hist>,
    /// The Scheme command batch now applying, if any: model edits made under
    /// the same batch merge into one undo step.
    batch: Option<u64>,
    /// The batch the last history entry belongs to.
    last_batch: Option<u64>,
    /// Source of local undo batches (grouping several model edits made by
    /// one native command, e.g. deleting the visible rows of a filter).
    local_batch: u64,
}

impl Default for History {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            batch: None,
            last_batch: None,
            // Far from the Scheme batches' sequence numbers.
            local_batch: u64::MAX / 2,
        }
    }
}

impl History {
    /// Push an entry; within one batch (a Scheme command, or a
    /// [`GridDoc::grouped`] native one) it joins the batch's single step.
    fn record(&mut self, entry: Hist) {
        match (self.batch, self.undo.last_mut()) {
            (Some(b), Some(last)) if self.last_batch == Some(b) => match last {
                Hist::Group(entries) => entries.push(entry),
                _ => {
                    let prev = std::mem::replace(last, Hist::Group(Vec::new()));
                    *last = Hist::Group(vec![prev, entry]);
                }
            },
            _ => self.undo.push(entry),
        }
        self.last_batch = self.batch;
        self.redo.clear();
    }

    /// The entry an undo (`undo`) or redo replays next, taken off its stack.
    fn take(&mut self, undo: bool) -> Option<Hist> {
        if undo {
            self.undo.pop()
        } else {
            self.redo.pop()
        }
    }

    /// File `entry`, just replayed, on the other stack. The next edit starts
    /// a step of its own.
    fn replayed(&mut self, entry: Hist, undo: bool) {
        self.last_batch = None;
        if undo {
            self.redo.push(entry);
        } else {
            self.undo.push(entry);
        }
    }

    /// Open a local batch; returns the batch to restore when it ends.
    fn begin_local(&mut self) -> Option<u64> {
        self.local_batch += 1;
        self.batch.replace(self.local_batch)
    }

    /// How many steps undo can take.
    fn len(&self) -> usize {
        self.undo.len()
    }

    /// Fold every entry pushed since the history was `depth` deep into one
    /// step (`undo-amalgamate-end`: a query-replace session). Untouched when
    /// it is shallower now (an undo mid-way).
    fn squash_since(&mut self, depth: usize) {
        if self.undo.len() > depth + 1 {
            let tail = self.undo.split_off(depth);
            self.undo.push(Hist::Group(tail));
        }
        // The next edit starts a step of its own.
        self.last_batch = None;
    }

    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// What an `.xlsx` grid carries besides its cells (all empty for CSV).
#[derive(Debug, Default)]
pub(super) struct XlsxState {
    /// What the file holds that a rewrite would drop (charts, styles, hidden
    /// sheets, …), and so saving over the file is refused.
    pub lossy: Vec<String>,
    /// The sheet names, in workbook order.
    pub sheets: Vec<String>,
    /// Which of them this buffer shows.
    pub sheet: usize,
    /// The workbook a sheet buffer (`report.xlsx<Costs>`) was opened from;
    /// such a buffer visits no file itself.
    pub source: Option<PathBuf>,
    /// The workbook's other sheets' values, by lower-case name, for
    /// `Costs!B2` references: from the file, then live from open sheet
    /// buffers ([`Editor::grid_sync_sheets_of`]).
    pub other_sheets: HashMap<String, sheets::formula::engine::SheetValues>,
    /// Cells the file stored as text that would otherwise be saved as
    /// another type (`"12"` as a number), with that text: saved as text while
    /// they still hold it (an edit, then undo, included).
    pub text: HashMap<(usize, usize), String>,
    /// `(data generation, formula evaluations)` when this sheet's values
    /// were last handed to the other open sheets.
    pub sheet_published: Option<(u64, u64)>,
    /// The workbook this sheet belongs to, shared with its other sheets'
    /// buffers, once it has several sheets (see `worksheets.rs`).
    pub book: Option<xlsx::Book>,
    /// Sheet operations an undo or redo just replayed here, for the editor
    /// to carry out across the workbook (`true`: undone).
    pub sheet_replays: Vec<(worksheets::SheetStep, bool)>,
}

/// A grid's state against the file on disk.
#[derive(Debug, Default)]
struct SaveState {
    /// Hash of the bytes last read from / written to disk, so auto-revert can
    /// tell our own save apart from an outside change.
    disk_hash: u64,
    /// The last save failed: stay modified even if undo returns to the
    /// workbook's saved point.
    failed: bool,
    /// `formats` as last saved (or loaded): formatting differing from it
    /// makes the buffer modified, since an `.xlsx` saves it.
    formats: CellFormats,
    /// String-pool size after the last load/compaction: edits leave orphaned
    /// strings in the append-only pool, reclaimed on save once they pile up.
    pool_baseline: usize,
}

/// What of a grid follows its cells through structural edits: formatting
/// set by hand, and the columns' and rows' sizes and hidden flags.
#[derive(Debug, Clone, PartialEq)]
struct Layout {
    formats: CellFormats,
    cols: view::Sizing,
    rows: view::Sizing,
    xlsx_text: HashMap<(usize, usize), String>,
}

/// What only a grid holds, kept while it's shown as raw text.
pub(super) struct GridStash {
    text: String,
    formats: CellFormats,
    style: sheets::grid::style::GridStyle,
    choices: HashMap<usize, Vec<String>>,
}

/// What `.` repeats.
#[derive(Debug, Clone)]
enum RepeatOp {
    Cmd(GridCmd),
    /// A committed cell edit: set the cursor cell to this text.
    SetText(String),
}

/// A background parse in flight for a large file.
pub(super) struct GridLoading {
    cancel: Arc<AtomicBool>,
    pub progress: Arc<AtomicUsize>,
    pub total: usize,
    /// A save was requested mid-load; run it when the load lands.
    save_after: bool,
}

/// The grid half of a [`Document`].
pub(super) struct GridDoc {
    pub wb: Workbook,
    pub view: GridView,
    /// Undo and redo, and the batches edits group into.
    history: History,
    pub loading: Option<GridLoading>,
    /// A `v`/`V`/`C-v`/`C-SPC` selection: motions extend it until Escape.
    /// (Shift-arrow selections aren't sticky — the next plain motion drops
    /// them, as in a spreadsheet.)
    sticky_sel: bool,
    last_repeat: Option<RepeatOp>,
    search: Option<String>,
    /// What was last read from or written to disk.
    save: SaveState,
    /// Lower-cased file extension, the dialect hint for re-parses.
    pub(super) ext: Option<String>,
    /// The mode line's range summary, recomputed after each command (not
    /// per frame — a whole-column selection can span a million cells).
    pub summary: String,
    /// Declarative styling set from Scheme (faces, number formats, rules).
    pub style: sheets::grid::style::GridStyle,
    /// Bold and colors set by hand (`grid-toggle-bold`, …); session only.
    pub formats: CellFormats,
    /// See [`next_epoch`].
    pub(super) epoch: u64,
    /// Values `grid-complete-cell` offers per column (`grid-column-choices`).
    pub(super) choices: HashMap<usize, Vec<String>>,
    /// The row filters in force (`grid-filter`, `C-x n n`).
    pub(super) filters: Vec<RowFilter>,
    /// `(epoch, layout generation)` the filters were last evaluated at.
    filter_layout: (u64, u64),
    pub(super) yank: Option<YankState>,
    /// `C-l` cycles middle → top → bottom while repeated.
    pub(super) recenter_phase: u8,
    /// What `grid-selection-changed-hook` last saw.
    hook_sel: Option<SelState>,
    /// The cell copy published for Scheme, keyed by `(epoch, generation)`.
    published: RefCell<PublishedCells>,
    /// The formula engine: which cells are formulas, their results, and
    /// recalculation (see `grid_formula.rs`).
    pub(super) formulas: sheets::formula::engine::Engine,
    /// A formula has existed in this buffer, so structural edits must
    /// re-index (a plain CSV never pays for the scan).
    pub(super) had_formulas: bool,
    /// What an `.xlsx` brought along: its sheets, what a rewrite would
    /// drop, and cells stored as text.
    pub(super) xlsx: XlsxState,
    /// A structural edit moved column widths, hidden columns or row heights
    /// (to persist with the file's layout).
    pub(super) layout_moved: bool,
    /// Cells the user changed in the current command, for
    /// `grid-cell-changed-hook` (drained by `grid_fire_changes`).
    changed: Vec<CellChange>,
    /// Wrap Text row heights by row: `(key, height)` (see `grid_wrap.rs`).
    pub(super) wrap_cache: HashMap<usize, (u64, f64)>,
}

impl Drop for GridDoc {
    fn drop(&mut self) {
        // Killing the buffer mid-load stops the parser at its next batch.
        if let Some(l) = &self.loading {
            l.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl GridDoc {
    pub(super) fn new(
        wb: Workbook,
        ext: Option<String>,
        disk_hash: u64,
        opts: &GridOptions,
    ) -> Self {
        // Nothing is frozen by default; `grid-toggle-freeze` opts in.
        let mut view = GridView::default();
        view.cols.default = opts.default_col_width.max(view::MIN_SIZE);
        let mut wb = wb;
        if let Some(h) = opts.auto_header
            && h != wb.header(SHEET)
        {
            wb.set_header(SHEET, h);
        }
        let pool_baseline = wb.pool().len();
        Self {
            wb,
            view,
            history: History::default(),
            loading: None,
            sticky_sel: false,
            last_repeat: None,
            search: None,
            save: SaveState {
                disk_hash,
                pool_baseline,
                ..SaveState::default()
            },
            ext,
            summary: String::new(),
            style: Default::default(),
            formats: CellFormats::default(),
            epoch: next_epoch(),
            choices: HashMap::new(),
            filters: Vec::new(),
            filter_layout: (0, 0),
            yank: None,
            recenter_phase: 0,
            hook_sel: None,
            published: RefCell::new(None),
            formulas: sheets::formula::engine::Engine::new(),
            had_formulas: false,
            xlsx: XlsxState::default(),
            layout_moved: false,
            changed: Vec::new(),
            wrap_cache: HashMap::new(),
        }
    }

    /// `wb` was just replaced by a fresh parse.
    pub(super) fn replaced_workbook(&mut self, opts: &GridOptions) {
        self.epoch = next_epoch();
        if let Some(h) = opts.auto_header
            && h != self.wb.header(SHEET)
        {
            self.wb.set_header(SHEET, h);
        }
        self.yank = None;
        // Positions mean nothing in the new data: drop hand formatting and
        // positional narrowing (`C-x n n`); filters by value re-apply.
        self.formats.clear();
        self.save.formats.clear();
        self.filters.retain(|f| matches!(f, RowFilter::Test { .. }));
        self.rebuild_formulas();
        self.refresh_derived();
    }

    /// Run `f`, merging the model edits it makes into one undo step.
    pub(super) fn grouped(&mut self, f: impl FnOnce(&mut Self)) {
        let saved = self.history.begin_local();
        f(self);
        self.history.batch = saved;
    }

    /// Whether row `r` is shown (not filtered out).
    pub(super) fn row_shown(&self, r: usize) -> bool {
        self.view.rows.shown(r)
    }

    /// Rows the filters always keep: the header and any frozen rows.
    fn pinned_rows(&self) -> usize {
        self.view
            .frozen_rows
            .max(usize::from(self.wb.header(SHEET)))
    }

    /// Re-run the filter stack over the current rows and install the result.
    /// Returns the number of data rows shown.
    pub(super) fn apply_filters(&mut self) -> usize {
        let (rows, _) = self.used();
        self.filter_layout = (self.epoch, self.wb.layout_generation());
        if self.filters.is_empty() {
            self.view.rows.set_only(None);
            return rows;
        }
        let pinned = self.pinned_rows().min(rows);
        let mut keep: Vec<usize> = (pinned..rows).collect();
        for f in &self.filters {
            match f {
                RowFilter::Test { col, test, .. } => {
                    keep.retain(|&r| test.test_value(self.cell(r, *col)));
                }
                RowFilter::Rows { rows: set, .. } => {
                    keep.retain(|r| set.binary_search(r).is_ok());
                }
            }
        }
        let shown_data = keep.len();
        let mut shown: Vec<usize> = (0..pinned).collect();
        shown.extend(keep);
        self.view
            .rows
            .set_only(Some(view::Only { shown, end: rows }));
        shown_data
    }

    /// Rows changed shape since the filters ran: re-run them (dropping a
    /// positional narrowing, which can't follow moved rows). Returns a
    /// message when something was dropped.
    fn refilter_if_reshaped(&mut self) -> Option<&'static str> {
        if self.filters.is_empty()
            || self.filter_layout == (self.epoch, self.wb.layout_generation())
        {
            return None;
        }
        let before = self.filters.len();
        self.filters.retain(|f| matches!(f, RowFilter::Test { .. }));
        self.apply_filters();
        (self.filters.len() < before)
            .then_some("Narrowing dropped: rows were added, removed, or moved")
    }

    /// The filter description for the mode line: `C>100 · 12/1,000 rows`.
    pub(super) fn filter_status(&self) -> String {
        if self.filters.is_empty() {
            return String::new();
        }
        let labels: Vec<&str> = self.filters.iter().map(RowFilter::label).collect();
        let (rows, _) = self.used();
        let pinned = self.pinned_rows().min(rows);
        let shown = self
            .view
            .rows
            .only()
            .map_or(rows, |o| o.shown.len())
            .saturating_sub(pinned);
        format!(
            "{} · {}/{} rows",
            labels.join(" & "),
            group_thousands(shown as f64),
            group_thousands(rows.saturating_sub(pinned) as f64)
        )
    }

    /// Recompute the columnar highlight rules when the data changed.
    pub(super) fn refresh_derived(&mut self) {
        let generation = self.epoch.wrapping_shl(32) ^ self.wb.generation();
        if !self.style.needs_refresh(generation) {
            return;
        }
        let rows = self.wb.used_rows(SHEET);
        let start = usize::from(self.wb.header(SHEET)).min(rows);
        let wb = &self.wb;
        self.style.refresh(generation, |col, f| {
            if col < wb.used_cols(SHEET) {
                wb.for_each_in_column(SHEET, col, start..rows, |_, v| f(v));
            }
        });
    }

    /// The cell copy for Scheme's synchronous reads (cached per edit).
    fn published_cells(&self) -> Option<Arc<CellsSnapshot>> {
        let (rows, cols) = self.used();
        if self.loading.is_some() || rows.saturating_mul(cols) > SYNC_READ_CELLS {
            return None;
        }
        let key = (self.epoch, self.wb.generation());
        let mut slot = self.published.borrow_mut();
        if let Some((k, cells)) = slot.as_ref()
            && *k == key
        {
            return Some(cells.clone());
        }
        let cells = Arc::new(self.wb.cells_snapshot(SHEET));
        *slot = Some((key, cells.clone()));
        Some(cells)
    }

    /// The cursor moved one shown cell `d`-ward (staying put at the edge).
    fn stepped(&self, d: Dir) -> Pos {
        let mut p = self.view.cursor;
        let i = view::coord_mut(&mut p, d.axis());
        *i = self.step(d.axis(), *i, d.forward());
        p
    }

    /// One shown row (column) on from `i` — down (right) when `forward`,
    /// else up (left) — staying put at the edge.
    pub(super) fn step(&self, axis: Axis, i: usize, forward: bool) -> usize {
        let a = self.view.axis(axis);
        if forward {
            a.next_visible(i + 1)
        } else {
            i.checked_sub(1)
                .and_then(|p| a.prev_visible(p))
                .unwrap_or(i)
        }
    }

    /// `i` if shown, else the nearest shown index — forward, or back when
    /// forward would leave the data.
    fn snap(axis: &view::Axis, i: usize, used: usize) -> usize {
        if axis.size(i) > 0.0 {
            return i;
        }
        let next = axis.next_visible(i);
        match axis.prev_visible(i) {
            Some(prev) if next >= used.max(1) => prev,
            _ => next,
        }
    }

    /// The cells of `sel` inside the data, skipping filtered-out rows.
    pub(super) fn visible_cells(&self, sel: &CellRange) -> Vec<Pos> {
        let (rows, cols) = self.used();
        let cols = sel.c0..sel.c1.saturating_add(1).min(cols);
        (sel.r0..sel.r1.saturating_add(1).min(rows))
            .filter(|&r| self.row_shown(r))
            .flat_map(|r| cols.clone().map(move |c| (r, c)))
            .collect()
    }

    /// The selection's shown rows as a block of text (empty past the data).
    pub(super) fn visible_block(&self, sel: &CellRange) -> Vec<Vec<String>> {
        let (rows, cols) = self.used();
        (sel.r0..=sel.r1)
            .filter(|&r| r >= rows || self.row_shown(r))
            .map(|r| {
                (sel.c0..=sel.c1)
                    .map(|c| {
                        if r < rows && c < cols {
                            self.cell(r, c).to_string()
                        } else {
                            String::new()
                        }
                    })
                    .collect()
            })
            .collect()
    }

    pub fn modified(&self) -> bool {
        self.wb.is_modified()
            || self.save.failed
            || self.formats != self.save.formats
            || self
                .xlsx
                .book
                .as_ref()
                .is_some_and(|b| b.borrow().structure_modified())
    }

    /// Record a sheet operation as an undo step (with the rest of a batch).
    pub(super) fn record_sheet_step(&mut self, step: worksheets::SheetStep) {
        self.record(Hist::Sheet(step));
    }

    /// Hash of the file as last read or written.
    pub(super) fn disk_hash(&self) -> u64 {
        self.save.disk_hash
    }

    /// The file was just written with bytes hashing to `hash` (a workbook
    /// saved from another of its sheets' buffers): record the saved point.
    pub(super) fn saved_as(&mut self, hash: u64) {
        self.mark_saved();
        self.save.failed = false;
        self.save.disk_hash = hash;
    }

    /// Record the data and the formatting as saved.
    /// Apply loaded per-cell formats and explicit row heights, then snapshot
    /// `save.formats` so unmodified saves know the baseline.
    pub(super) fn apply_cell_layout(
        &mut self,
        formats: impl IntoIterator<Item = ((usize, usize), sheets::grid::cellfmt::CellFmt)>,
        rows: impl IntoIterator<Item = (usize, f64)>,
    ) {
        for ((r, c), f) in formats {
            self.formats.set(r, c, f);
        }
        for (r, h) in rows {
            self.view.rows.set(r, h);
        }
        self.save.formats = self.formats.clone();
    }

    pub fn mark_saved(&mut self) {
        self.wb.mark_saved();
        self.save.formats = self.formats.clone();
    }

    pub fn used(&self) -> (usize, usize) {
        (self.wb.used_rows(SHEET), self.wb.used_cols(SHEET))
    }

    /// What a cell shows: a formula's result, a value spilled into it,
    /// anything else as stored. (For the text to *edit*, see
    /// [`GridDoc::source`].)
    pub fn cell(&self, r: usize, c: usize) -> &str {
        let raw = self.wb.cell(SHEET, r, c);
        if sheets::formula::engine::is_formula(raw) {
            self.formulas.shown(r, c).unwrap_or("#CALC!")
        } else if raw.is_empty() && self.formulas.has_spills() {
            self.formulas.spilled_shown(r, c).unwrap_or(raw)
        } else {
            raw
        }
    }

    /// What a cell displays on screen after applying any hand-set cell number
    /// format or column-level display format (header rows stay unformatted).
    pub(in crate::editor) fn displayed_cell(
        &self,
        r: usize,
        c: usize,
    ) -> std::borrow::Cow<'_, str> {
        let value = self.cell(r, c);
        if value.is_empty() {
            return std::borrow::Cow::Borrowed(value);
        }
        let header_row = r == 0 && self.wb.header(SHEET);
        let by_cell = if self.formats.touches_col(c) {
            self.formats
                .get(r, c)
                .num
                .and_then(|code| self.number_formatted(r, c, code))
        } else {
            None
        };
        if let Some((text, _)) = by_cell {
            return std::borrow::Cow::Owned(text);
        }
        if !header_row
            && self.style.touches(c)
            && let Some(text) = self.style.display(c, value)
        {
            return std::borrow::Cow::Owned(text);
        }
        std::borrow::Cow::Borrowed(value)
    }

    pub fn selection(&self) -> CellRange {
        self.view.selection(self.used())
    }

    /// Bytes for a save-as to `target`: a `.tsv`/`.csv`/`.psv` extension
    /// that implies another delimiter rewrites every row with it.
    pub fn bytes_for(&self, target: &Path) -> std::io::Result<Vec<u8>> {
        let ext = ext_of(target);
        if ext.as_deref() == Some("xlsx") {
            return Ok(self.xlsx_bytes());
        }
        if let Some(what) = self.csv_would_lose() {
            return Err(std::io::Error::other(format!(
                "this grid has {what}, which CSV can't store — save it as .xlsx"
            )));
        }
        let current = self.wb.dialect();
        if let Some(e) = self.encoding_error() {
            return Err(std::io::Error::other(e));
        }
        Ok(
            match ext.and_then(|e| sheets::grid::dialect::Dialect::delimiter_for_extension(&e)) {
                Some(d) if d != current.delimiter => {
                    sheets::grid::write::to_bytes_with_dialect(&self.wb, &current.with_delimiter(d))
                }
                // CSV-type target: CSV, even from an .xlsx grid.
                _ => sheets::grid::write::to_bytes(&self.wb),
            },
        )
    }

    /// Why the file can't be written in its encoding, if it can't: a typed
    /// character that a Windows-1252 file can't hold.
    pub fn encoding_error(&self) -> Option<String> {
        if self.is_xlsx() {
            return None;
        }
        let ch = sheets::grid::write::unencodable(&self.wb, self.wb.dialect())?;
        Some(format!(
            "{ch:?} can't be stored in this file's Windows-1252 encoding — remove it to save"
        ))
    }

    /// A synchronous save path (save-all on quit, `save-some-buffers`) just
    /// wrote [`Self::bytes`]: record the saved point.
    pub fn saved_externally(&mut self) {
        self.mark_saved();
        self.save.failed = false;
        self.save.disk_hash = bytes_hash(&self.bytes());
    }

    /// The file's bytes as they should be written now (CSV, or `.xlsx` for
    /// a grid visiting one).
    pub fn bytes(&self) -> Vec<u8> {
        if self.is_xlsx() {
            self.xlsx_bytes()
        } else {
            sheets::grid::write::to_bytes(&self.wb)
        }
    }

    /// Run a workbook mutation, recording it in the grid history only when
    /// the workbook actually took an undo step (a no-op edit must not make
    /// the next `u` undo something older).
    pub(super) fn model_op<R>(&mut self, f: impl FnOnce(&mut Workbook) -> R) -> R {
        let before = self.wb.undo_depth();
        // Formulas and layout as they were, in case this edit moves cells
        // around. The formula snapshot is the engine's, which hasn't seen
        // the log yet (`absorb_changes` takes it after the command).
        let snap = self.formula_snapshot();
        let mark = self.wb.change_mark();
        let out = f(&mut self.wb);
        let mut layout = None;
        if snap.is_some() || self.has_layout() {
            // Peek at what the edit did; a structural one rewrites the
            // references it moved (one more model step, same undo entry)
            // and carries the layout along with its cells. Cell changes
            // move nothing, so only the structural ones are kept.
            let structural = |changes: &[Change]| -> Vec<Change> {
                changes
                    .iter()
                    .filter(|c| !matches!(c, Change::Cells(_)))
                    .cloned()
                    .collect()
            };
            let moved = structural(self.wb.changes_since(mark));
            if !moved.is_empty() {
                if self.has_layout() {
                    // `f` only touched the workbook: this is still the
                    // layout from before the edit (earlier edits in this
                    // command already carried it along theirs).
                    let before = self.layout();
                    self.remap_layout(&moved);
                    let after = self.layout();
                    if before != after {
                        layout = Some(Box::new((before, after)));
                        self.layout_moved = true;
                    }
                }
                if let Some(snap) = snap {
                    // The snapshot predates every change in the log, so
                    // all of them apply to it.
                    let all = structural(self.wb.changes_since(0));
                    self.rewrite_after(&all, snap);
                }
            }
        }
        let steps = self.wb.undo_depth().saturating_sub(before);
        if steps > 0 {
            self.record(Hist::Model { steps, layout });
        }
        out
    }

    /// Push a history entry (see [`History::record`]).
    fn record(&mut self, entry: Hist) {
        self.history.record(entry);
    }

    /// Undo (`undo`) or redo one history entry. Returns the cell to put the
    /// cursor on, and whether column/row layout changed (to persist it).
    fn replay(&mut self, entry: &Hist, undo: bool) -> (Option<Pos>, bool) {
        match entry {
            Hist::Model { steps, layout } => {
                let mut pos = None;
                for _ in 0..*steps {
                    pos = if undo { self.wb.undo() } else { self.wb.redo() }.or(pos);
                }
                if let Some(l) = layout {
                    self.set_layout(if undo { &l.0 } else { &l.1 }.clone());
                }
                (pos, layout.is_some())
            }
            Hist::Format(cells) => {
                if undo {
                    for &((r, c), before, _) in cells.iter().rev() {
                        self.formats.set(r, c, before);
                    }
                } else {
                    for &((r, c), _, after) in cells {
                        self.formats.set(r, c, after);
                    }
                }
                (cells.first().map(|&(pos, ..)| pos), false)
            }
            Hist::Resize {
                axis,
                idx,
                old,
                new,
            } => {
                self.view
                    .axis_mut(*axis)
                    .set(*idx, if undo { *old } else { *new });
                (None, true)
            }
            Hist::Hide { cols, hidden } => {
                for &c in cols {
                    self.view.cols.set_hidden(c, *hidden != undo);
                }
                (None, true)
            }
            Hist::Sheet(step) => {
                self.xlsx.sheet_replays.push((step.clone(), undo));
                (None, false)
            }
            Hist::Group(entries) => {
                let (mut pos, mut layout) = (None, false);
                let mut step = |g: &mut Self, e: &Hist| {
                    let (p, l) = g.replay(e, undo);
                    pos = p.or(pos);
                    layout |= l;
                };
                if undo {
                    entries.iter().rev().for_each(|e| step(self, e));
                } else {
                    entries.iter().for_each(|e| step(self, e));
                }
                (pos, layout)
            }
        }
    }

    fn layout(&self) -> Layout {
        Layout {
            formats: self.formats.clone(),
            cols: self.view.cols.sizing(),
            rows: self.view.rows.sizing(),
            xlsx_text: self.xlsx.text.clone(),
        }
    }

    fn set_layout(&mut self, layout: Layout) {
        self.formats = layout.formats;
        self.view.cols.set_sizing(layout.cols);
        self.view.rows.set_sizing(layout.rows);
        self.xlsx.text = layout.xlsx_text;
    }

    /// Whether anything would need to follow cells through an edit.
    fn has_layout(&self) -> bool {
        !self.formats.is_empty()
            || !self.xlsx.text.is_empty()
            || self.view.cols.has_sizing()
            || self.view.rows.has_sizing()
    }

    /// Change the hand-set formatting of `cells` with `f`, as one undo step
    /// (merged with the rest of a Scheme batch). Returns how many cells
    /// changed.
    pub(super) fn format_cells(
        &mut self,
        cells: impl IntoIterator<Item = Pos>,
        f: impl Fn(CellFmt) -> CellFmt,
    ) -> usize {
        let mut changed = Vec::new();
        for (r, c) in cells {
            let before = self.formats.get(r, c);
            let after = f(before);
            if after != before {
                self.formats.set(r, c, after);
                changed.push(((r, c), before, after));
            }
        }
        let n = changed.len();
        if n > 0 {
            self.record(Hist::Format(changed));
        }
        n
    }

    /// Give each of `cells` its own formatting, as one undo step. Returns
    /// how many cells changed.
    pub(super) fn set_formats(&mut self, cells: impl IntoIterator<Item = (Pos, CellFmt)>) -> usize {
        let mut changed = Vec::new();
        for ((r, c), after) in cells {
            let before = self.formats.set(r, c, after);
            if after != before {
                changed.push(((r, c), before, after));
            }
        }
        let n = changed.len();
        if n > 0 {
            self.record(Hist::Format(changed));
        }
        n
    }

    /// Depth of the grid's undo history.
    pub(super) fn hist_len(&self) -> usize {
        self.history.len()
    }

    /// Merge the undo steps taken since the history was `depth` deep into
    /// one.
    pub(super) fn squash_undo_since(&mut self, depth: usize) {
        self.history.squash_since(depth);
    }

    /// Set column (or row) `idx`'s size, as an undo step.
    fn resize(&mut self, axis: Axis, idx: usize, size: f64) {
        let sizes = self.view.axis_mut(axis);
        // The stored size, not the shown one: a hidden column shows as 0,
        // and its new size must still be recorded (and undo to the old).
        let old = sizes.base(idx);
        sizes.set(idx, size);
        let new = sizes.base(idx);
        if (old - new).abs() > f64::EPSILON {
            self.record(Hist::Resize {
                axis,
                idx,
                old,
                new,
            });
        }
    }

    /// Hide (or show) columns as one undo step. Returns how many changed.
    pub(super) fn set_cols_hidden(
        &mut self,
        cols: impl IntoIterator<Item = usize>,
        hidden: bool,
    ) -> usize {
        let changed: Vec<usize> = cols
            .into_iter()
            .filter(|&c| self.view.cols.shown(c) == hidden)
            .collect();
        for &c in &changed {
            self.view.cols.set_hidden(c, hidden);
        }
        let n = changed.len();
        if n > 0 {
            self.record(Hist::Hide {
                cols: changed,
                hidden,
            });
        }
        n
    }

    /// Drop the selection (and its stickiness).
    pub(super) fn deselect(&mut self) {
        self.view.anchor = None;
        self.sticky_sel = false;
    }

    /// Up past the first shown row selects the cursor's column; left past
    /// the first shown column selects its row — as if the cursor stepped
    /// onto the header. A sticky (visual) selection is left alone.
    fn select_line_at_edge(&mut self, kind: SelKind) {
        if !self.sticky_sel {
            self.view.anchor = Some(self.view.cursor);
            self.view.sel_kind = kind;
        }
        self.view.reveal_cursor();
    }

    /// Whether whole rows or columns (`kind`) are selected.
    fn line_selected(&self, kind: SelKind) -> bool {
        self.view.anchor.is_some() && self.view.sel_kind == kind
    }

    /// Stepping back off the header: Down from selected columns (Right from
    /// selected rows) at the edge drops the selection and leaves the cursor
    /// where it was. True when it did.
    fn leave_line_at_edge(&mut self, kind: SelKind) -> bool {
        let at_edge = match kind {
            SelKind::Cols => self.step(Axis::Rows, self.view.cursor.0, false) == self.view.cursor.0,
            _ => self.step(Axis::Cols, self.view.cursor.1, false) == self.view.cursor.1,
        };
        let line = !self.sticky_sel && self.line_selected(kind);
        if at_edge && line {
            self.view.anchor = None;
        }
        at_edge && line
    }

    /// Move the cursor, keeping or dropping the selection anchor.
    pub(super) fn move_to(&mut self, r: usize, c: usize, extend: bool) {
        let (rows, cols) = self.used();
        let r = Self::snap(&self.view.rows, r.min(view::MAX_INDEX), rows);
        let c = Self::snap(&self.view.cols, c.min(view::MAX_INDEX), cols);
        if extend {
            if self.view.anchor.is_none() {
                self.view.anchor = Some(self.view.cursor);
                self.view.sel_kind = SelKind::Cells;
            }
        } else if !self.sticky_sel {
            self.view.anchor = None;
        }
        self.view.cursor = (r, c);
        self.view.reveal_cursor();
    }

    /// Excel's Ctrl+Arrow: from a filled cell with a filled neighbour, go to
    /// the end of the filled run; otherwise to the next filled cell; with
    /// nothing further, to the edge of the data.
    fn edge(&self, dr: isize, dc: isize) -> (usize, usize) {
        let (mut r, mut c) = self.view.cursor;
        let (rows, cols) = self.used();
        let in_data = |r: usize, c: usize| r < rows && c < cols;
        let step = |r: usize, c: usize| -> Option<(usize, usize)> {
            let nr = r.checked_add_signed(dr)?;
            let nc = c.checked_add_signed(dc)?;
            (nr <= view::MAX_INDEX && nc <= view::MAX_INDEX).then_some((nr, nc))
        };
        let filled = |r: usize, c: usize| in_data(r, c) && !self.cell(r, c).is_empty();
        let Some((nr, nc)) = step(r, c) else {
            return (r, c);
        };
        if filled(r, c) && filled(nr, nc) {
            (r, c) = (nr, nc);
            while let Some((nr, nc)) = step(r, c) {
                if !filled(nr, nc) {
                    break;
                }
                (r, c) = (nr, nc);
            }
            return (r, c);
        }
        let (mut tr, mut tc) = (nr, nc);
        loop {
            if filled(tr, tc) {
                return (tr, tc);
            }
            // Past the data in the direction of travel: stop at its edge.
            let past = (dr > 0 && tr + 1 >= rows) || (dc > 0 && tc + 1 >= cols);
            if past || !(in_data(tr, tc) || (dr < 0 || dc < 0)) {
                let er = if dr > 0 {
                    rows.saturating_sub(1).max(r)
                } else {
                    tr
                };
                let ec = if dc > 0 {
                    cols.saturating_sub(1).max(c)
                } else {
                    tc
                };
                return (er, ec);
            }
            match step(tr, tc) {
                Some(p) => (tr, tc) = p,
                None => return (tr, tc),
            }
        }
    }

    fn last_filled_col(&self, r: usize) -> usize {
        (0..self.wb.used_cols(SHEET))
            .rev()
            .find(|&c| !self.cell(r, c).is_empty())
            .unwrap_or(0)
    }

    /// Approximate pixel width (unzoomed) needed to show column `c`, from the
    /// widest text among `rows`. The editor font is monospace, so a char count
    /// times the advance is exact for most text.
    fn fit_width(&self, c: usize, rows: impl Iterator<Item = usize>, char_w: f64, max: f64) -> f64 {
        // Measure what the cell shows: a number format can make `249.00`
        // draw as `$249.00` (the header row is never formatted).
        let header = self.wb.header(SHEET);
        let chars = rows
            .map(|r| {
                let raw = self.cell(r, c);
                let shown = if header && r == 0 {
                    None
                } else {
                    self.style.display(c, raw)
                };
                shown
                    .as_deref()
                    .unwrap_or(raw)
                    .lines()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0);
        if chars == 0 {
            return self.view.cols.default;
        }
        (chars as f64 * char_w + 10.0).clamp(view::MIN_SIZE, max.max(view::MIN_SIZE))
    }

    /// Name box and contents for the formula bar (or the echo fallback).
    pub fn bar_text(&self) -> (String, String) {
        if let Some(e) = &self.view.edit {
            return (self.name_box_for(e.row, e.col), e.text.clone());
        }
        let sel = self.selection();
        if !sel.is_single() {
            return (range_name(&sel), String::new());
        }
        let (r, c) = self.view.cursor;
        let content = self
            .spill_source(r, c)
            .unwrap_or_else(|| self.source(r, c).into_owned());
        (self.name_box_for(r, c), content)
    }

    fn name_box_for(&self, r: usize, c: usize) -> String {
        let name = cell_name(r, c);
        if self.wb.header(SHEET) && r > 0 {
            let header = self.cell(0, c);
            if !header.is_empty() {
                return format!("{name} · {header}");
            }
        }
        name
    }

    /// `24 cells · Sum 1,204 · Avg 50.2` for a multi-cell selection.
    pub fn range_summary(&self) -> String {
        let sel = self.selection();
        if sel.is_single() {
            return String::new();
        }
        let (rows, cols) = self.used();
        let (mut count, mut nums, mut sum) = (0usize, 0usize, 0f64);
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        let filtered = self.view.rows.only().is_some();
        if sel.r0 < rows {
            let row_end = (sel.r1 + 1).min(rows);
            // Column-wise bulk iteration: a whole-column selection walks the
            // chunks once instead of looking up every cell.
            for c in sel.c0..=sel.c1.min(cols.saturating_sub(1)) {
                if c >= cols {
                    break;
                }
                self.wb
                    .for_each_in_column(SHEET, c, sel.r0..row_end, |r, v| {
                        if v.is_empty() || (filtered && !self.view.rows.shown(r)) {
                            return;
                        }
                        count += 1;
                        if let Some(n) = sheets::grid::infer::cell_number(v) {
                            nums += 1;
                            sum += n;
                            lo = lo.min(n);
                            hi = hi.max(n);
                        }
                    });
            }
        }
        let mut out = format!("{} cells", group_thousands(count as f64));
        if nums > 0 {
            out.push_str(&format!(
                " · Sum {} · Avg {} · Min {} · Max {}",
                fmt_num(sum),
                fmt_num(sum / nums as f64),
                fmt_num(lo),
                fmt_num(hi)
            ));
        }
        out
    }

    /// Set cells as one edit made by the user, queueing `(row, col, old,
    /// new)` for each cell that actually changed — what
    /// `grid-cell-changed-hook` receives (see [`Self::changed`]).
    pub(super) fn set_cells_tracked(&mut self, edits: &[(usize, usize, String)]) {
        // What the user typed becomes what's stored (`=…` → a formula).
        let edits: Vec<(usize, usize, String)> = edits
            .iter()
            .map(|(r, c, t)| (*r, *c, formula::stored_input(t)))
            .collect();
        let changes: Vec<CellChange> = edits
            .iter()
            .filter_map(|(r, c, new)| {
                let old = self.wb.cell(SHEET, *r, *c);
                (old != new).then(|| {
                    let shown = |t: &str| sheets::formula::engine::display_text(t).to_string();
                    (*r, *c, shown(old), shown(new))
                })
            })
            .collect();
        match edits.as_slice() {
            _ if changes.is_empty() => {}
            [(r, c, text)] => {
                self.model_op(|wb| wb.set_cell(SHEET, *r, *c, text));
            }
            edits => {
                self.model_op(|wb| wb.set_cells(SHEET, edits));
            }
        }
        self.changed.extend(changes);
    }

    /// What Scheme's `grid-*` reads see (published with every snapshot).
    pub fn snapshot(&self) -> crate::script::GridSnapshot {
        let (rows, cols) = self.used();
        let sel = self.selection();
        let header = self.wb.header(SHEET);
        crate::script::GridSnapshot {
            cursor: self.view.cursor,
            selection: (sel.r0, sel.c0, sel.r1, sel.c1),
            rows,
            cols,
            // What the cursor cell shows (its result, for a formula), or the
            // text being typed.
            value: match &self.view.edit {
                Some(e) => e.text.clone(),
                None => self
                    .cell(self.view.cursor.0, self.view.cursor.1)
                    .to_string(),
            },
            formula: {
                let (r, c) = self.view.cursor;
                self.is_formula_at(r, c)
                    .then(|| self.source(r, c).to_string())
            },
            header,
            header_names: if header {
                (0..cols).map(|c| self.cell(0, c).to_string()).collect()
            } else {
                Vec::new()
            },
            col_types: (0..cols)
                .map(|c| self.wb.col_type(SHEET, c).name().to_string())
                .collect(),
            frozen_rows: self.view.frozen_rows,
            frozen_cols: self.view.frozen_cols,
            zoom: f64::from(self.view.zoom) * 100.0,
            editing: self.view.edit.is_some(),
            cells: self.published_cells(),
            filter: self.view.rows.only().cloned(),
            visible_rows: self.view.rows.only().map_or(rows, |o| o.shown.len()),
            sheets: self.xlsx.sheets.clone(),
            sheet: self.xlsx.sheets.get(self.xlsx.sheet).cloned(),
        }
    }

    /// `C7 · int` (or `B2:D9`) for the mode line.
    pub fn cell_status(&self) -> String {
        let sel = self.selection();
        if !sel.is_single() {
            return range_name(&sel);
        }
        let (r, c) = self.view.cursor;
        let ty = self.wb.col_type(SHEET, c).name();
        format!("{} · {ty}", cell_name(r, c))
    }

    /// Whether column `c` should be right-aligned (numbers, like Excel).
    pub fn right_aligned(&self, c: usize) -> bool {
        match self.style.align(c) {
            Some(a) => a == sheets::grid::style::Align::Right,
            None => matches!(self.wb.col_type(SHEET, c), ColType::Int | ColType::Float),
        }
    }
}

/// What a grid command did, for the editor to report.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Outcome {
    /// For the echo area.
    pub msg: Option<Cow<'static, str>>,
    /// Column/row layout changed: save the view sidecar.
    pub persist_view: bool,
}

impl Outcome {
    fn msg(msg: impl Into<Cow<'static, str>>) -> Self {
        Self {
            msg: Some(msg.into()),
            persist_view: false,
        }
    }

    fn persist() -> Self {
        Self {
            msg: None,
            persist_view: true,
        }
    }

    fn and_persist(self) -> Self {
        Self {
            persist_view: true,
            ..self
        }
    }
}

/// What a grid command reads from the editor besides the grid.
#[derive(Debug, Clone, Copy)]
pub(super) struct CmdEnv {
    /// The typed count (0 = none).
    pub count: usize,
    /// A `C-u` flag (see [`GridCmd::prefix_is_flag`]).
    pub flag: bool,
    /// One monospace advance at 100% zoom, for column widths.
    pub char_w: f64,
    /// `grid-max-autofit-width`.
    pub max_fit: f64,
}

impl Default for CmdEnv {
    fn default() -> Self {
        Self {
            count: 0,
            flag: false,
            char_w: 7.0,
            max_fit: GridOptions::default().max_autofit_width,
        }
    }
}

impl GridDoc {
    /// Apply a grid command that only touches this grid (motion, selection,
    /// structure, sizes, view toggles, undo). `Err` is a refusal to report,
    /// with nothing changed. Commands that need the editor (the clipboard,
    /// prompts, Scheme) are [`Editor::grid_command`]'s; here they do nothing.
    pub(super) fn apply(
        &mut self,
        cmd: GridCmd,
        env: &CmdEnv,
    ) -> Result<Outcome, Cow<'static, str>> {
        use GridCmd::*;
        if let Some(done) = self.apply_cursors(cmd) {
            return done.map(|()| Outcome::default());
        }
        let (r, c) = self.view.cursor;
        let (rows, cols) = self.used();
        match cmd {
            // Across a whole-line selection, step it to take in the next line.
            Move(d) if self.line_selected(line_kind(d.axis())) => {
                let (nr, nc) = self.stepped(d);
                self.move_to(nr, nc, true);
            }
            Move(Dir::Left) if self.stepped(Dir::Left) == (r, c) => {
                self.select_line_at_edge(SelKind::Rows)
            }
            Move(Dir::Right) if self.leave_line_at_edge(SelKind::Rows) => {}
            Move(Dir::Up) if self.stepped(Dir::Up) == (r, c) => {
                self.select_line_at_edge(SelKind::Cols)
            }
            Move(Dir::Down) if self.leave_line_at_edge(SelKind::Cols) => {}
            Move(d) | Extend(d) => {
                let (nr, nc) = self.stepped(d);
                self.move_to(nr, nc, matches!(cmd, Extend(_)));
            }
            NextCell => {
                if cols > 0 && c + 1 >= cols && r + 1 < rows.max(r + 2) {
                    self.move_to(self.step(Axis::Rows, r, true), 0, false);
                } else {
                    self.move_to(r, self.step(Axis::Cols, c, true), false);
                }
            }
            PreviousCell => {
                if c == 0 && r > 0 {
                    let last = cols.saturating_sub(1);
                    self.move_to(self.step(Axis::Rows, r, false), last, false);
                } else {
                    self.move_to(r, self.step(Axis::Cols, c, false), false);
                }
            }
            Edge(d) => {
                let (dr, dc) = d.delta();
                let (nr, nc) = self.edge(dr, dc);
                self.move_to(nr, nc, false);
            }
            RowStart => self.move_to(r, 0, false),
            RowFirstNonEmpty => {
                let first = (0..cols)
                    .find(|&k| !self.cell(r, k).is_empty())
                    .unwrap_or(0);
                self.move_to(r, first, false);
            }
            RowEnd => {
                let last = self.last_filled_col(r);
                self.move_to(r, last, false);
            }
            GotoFirstRow => self.move_to(0, c, false),
            GotoLastRow => {
                let target = if env.count > 0 {
                    env.count - 1
                } else {
                    rows.saturating_sub(1)
                };
                self.move_to(target, c, false);
            }
            GotoColumn => self.move_to(r, env.count.saturating_sub(1), false),
            GotoFirstCell => self.move_to(0, 0, false),
            GotoLastCell => self.move_to(rows.saturating_sub(1), cols.saturating_sub(1), false),
            PageDown | PageUp | HalfPageDown | HalfPageUp => self.page(cmd),
            SelectCells | SelectRows | SelectColumns => self.toggle_select(match cmd {
                SelectCells => SelKind::Cells,
                SelectRows => SelKind::Rows,
                _ => SelKind::Cols,
            }),
            SelectAll => {
                self.view.anchor = Some((0, 0));
                self.view.cursor = (rows.saturating_sub(1), cols.saturating_sub(1));
                self.view.sel_kind = SelKind::Cells;
                self.sticky_sel = true;
            }
            SelectCancel => self.deselect(),
            EditStart | EditEnd => {
                let text = self.source(r, c).to_string();
                self.view.edit = Some(CellEdit::new(r, c, &text, text.clone(), cmd == EditEnd));
                self.view.spread = if cmd == EditEnd {
                    Spread::Append
                } else {
                    Spread::Insert
                };
                self.view.reveal_cursor();
            }
            EditReplace => {
                let text = self.source(r, c).to_string();
                self.view.edit = Some(CellEdit::new(r, c, &text, String::new(), true));
                self.view.spread = Spread::Replace;
                self.view.reveal_cursor();
            }
            Clear => self.clear_selection(env.flag),
            DeleteRow => self.delete_selected_rows(),
            DeleteColumn => self.delete_selected_cols(),
            InsertRowBelow | InsertRowAbove => {
                let at = if cmd == InsertRowBelow { r + 1 } else { r };
                if at <= rows {
                    self.model_op(|wb| wb.insert_rows(SHEET, at, 1));
                }
                self.move_to(at, c, false);
            }
            InsertColumnRight | InsertColumnLeft => {
                let at = if cmd == InsertColumnRight { c + 1 } else { c };
                if at <= cols {
                    self.model_op(|wb| wb.insert_cols(SHEET, at, 1));
                }
                self.move_to(r, at, false);
            }
            SortAscending | SortDescending => return Ok(self.sort(cmd == SortDescending)),
            Undo | Redo => return self.undo_redo(cmd == Undo),
            Repeat => {
                // (Repeating a command is the editor's: it may need it.)
                if let Some(RepeatOp::SetText(text)) = self.last_repeat.clone() {
                    self.set_cells_tracked(&[(r, c, text)]);
                }
            }
            WidenColumn | NarrowColumn => {
                let w = self.view.cols.size(c);
                let step = env.char_w.max(1.0);
                let nw = if cmd == WidenColumn {
                    w + step
                } else {
                    (w - step).max(view::MIN_SIZE)
                };
                self.resize(Axis::Cols, c, nw);
                return Ok(Outcome::persist());
            }
            AutofitColumn | AutofitColumnFull => {
                self.autofit(c, cmd == AutofitColumnFull, env);
                return Ok(Outcome::persist());
            }
            TallerRow | ShorterRow => {
                let h = self.view.rows.size(r);
                let nh = if cmd == TallerRow {
                    h + 5.0
                } else {
                    (h - 5.0).max(view::MIN_SIZE)
                };
                self.resize(Axis::Rows, r, nh);
                return Ok(Outcome::persist());
            }
            ZoomIn | ZoomOut | ZoomReset => {
                match cmd {
                    ZoomIn => self.view.step_zoom(1),
                    ZoomOut => self.view.step_zoom(-1),
                    _ => self.view.zoom = 1.0,
                }
                self.view.reveal_cursor();
                let pct = (self.view.zoom * 100.0).round();
                return Ok(Outcome::msg(format!("Zoom {pct}%")).and_persist());
            }
            ToggleHeader => {
                let h = !self.wb.header(SHEET);
                self.wb.set_header(SHEET, h);
                let msg = if h {
                    "Row 1 is a header"
                } else {
                    "Row 1 is data"
                };
                return Ok(Outcome::msg(msg).and_persist());
            }
            ToggleFreeze => return Ok(self.toggle_freeze().and_persist()),
            FreezePanes => return Ok(self.freeze_panes().and_persist()),
            FreezeFirstColumn => return Ok(self.freeze_first_column().and_persist()),
            FormulaBar => self.view.bar_visible = !self.view.bar_visible,
            NextProblem => return Ok(self.next_problem()),
            ShowFormulas => {
                self.view.show_formulas = !self.view.show_formulas;
                return Ok(Outcome::msg(if self.view.show_formulas {
                    "Showing formulas"
                } else {
                    "Showing results"
                }));
            }
            // The editor's (see `Editor::grid_command`).
            EditPopup | Cut | Yank | Paste | PasteValues | PasteFormats | PasteTranspose
            | FormulasToValues | YankPop | Goto | SearchForward | SearchBackward | SearchNext
            | SearchPrevious | ViewAsText | ExchangeAnchor | Recenter | JumpToColumn
            | KillToRowEnd | Upcase | Downcase | Capitalize | CopyDown | CompleteCell
            | MoveLine(_) | HideColumn | ShowColumns | NarrowToSelection | Filter
            | FilterByValue | Widen | CopyAsOrg | CopyAsMarkdown | CopyAsJson | ToggleBold
            | CycleTextColor | CycleFillColor | ToggleWrap | ClearFormat | FormatGeneral
            | FormatNumber | FormatCurrency | FormatPercent | FormatDate | FormatText
            | IncreaseDecimals | DecreaseDecimals | TracePrecedents | TraceDependents
            | GridMode | ToggleView | CellPopupCommit | CellPopupAbort | OrgTableToGrid
            | Recalculate | SelectMatching => {}
            // [`Self::apply_cursors`]'s.
            AddCursorBelow
            | AddCursorAbove
            | KeepPrimaryCursor
            | RemovePrimaryCursor
            | RotateCursorsForward
            | RotateCursorsBackward => {}
            // Range fill: the editor's too.
            FillDown | FillRight | FillSelection => {}
        }
        Ok(Outcome::default())
    }

    /// A page (or half a page) up or down: the view scrolls with the cursor.
    fn page(&mut self, cmd: GridCmd) {
        use GridCmd::*;
        let (r, c) = self.view.cursor;
        let page = self.view.page_rows();
        let n = if matches!(cmd, PageDown | PageUp) {
            page
        } else {
            (page / 2).max(1)
        };
        let down = matches!(cmd, PageDown | HalfPageDown);
        let mut nr = r;
        for _ in 0..n {
            nr = self.step(Axis::Rows, nr, down);
        }
        let dy = self.view.rows.start(nr) - self.view.rows.start(r);
        self.view.scroll_y += dy;
        self.view.clamp_scroll();
        self.move_to(nr, c, false);
    }

    /// `v` / `V` / `C-v`: start a sticky selection of `kind`, or end one.
    fn toggle_select(&mut self, kind: SelKind) {
        if self.sticky_sel && self.view.sel_kind == kind {
            self.deselect();
        } else {
            self.view.anchor.get_or_insert(self.view.cursor);
            self.view.sel_kind = kind;
            self.sticky_sel = true;
        }
    }

    /// Empty the selection's shown cells; with `whole_rows` (`C-u C-d`),
    /// the selection's whole rows.
    fn clear_selection(&mut self, whole_rows: bool) {
        let mut sel = self.selection();
        if whole_rows {
            sel.c0 = 0;
            sel.c1 = self.used().1.saturating_sub(1);
        }
        let mut edits: Vec<(usize, usize, String)> = self
            .visible_cells(&sel)
            .into_iter()
            .map(|(r, c)| (r, c, String::new()))
            .collect();
        // Helix's extra cursors are cleared with it.
        edits.extend(
            self.view
                .cursors
                .iter()
                .map(|&(r, c)| (r, c, String::new())),
        );
        if !edits.is_empty() {
            self.set_cells_tracked(&edits);
        }
    }

    /// Delete the selected rows (or the cursor's).
    fn delete_selected_rows(&mut self) {
        let (r, c) = self.view.cursor;
        let rows = self.used().0;
        let sel = self.selection();
        let (r0, n) = if self.view.anchor.is_some() {
            (sel.r0, sel.rows())
        } else {
            (r, 1)
        };
        if r0 < rows {
            let n = n.min(rows - r0);
            if self.view.rows.only().is_some() {
                // Under a filter, only the rows on screen go (as in a
                // spreadsheet): delete them bottom-up, one step.
                let doomed: Vec<usize> = (r0..r0 + n).filter(|&k| self.row_shown(k)).collect();
                self.grouped(|g| {
                    for &k in doomed.iter().rev() {
                        g.model_op(|wb| wb.delete_rows(SHEET, k, 1));
                    }
                });
            } else {
                self.model_op(|wb| wb.delete_rows(SHEET, r0, n));
            }
        }
        self.deselect();
        self.move_to(r0, c, false);
    }

    /// Delete the selected columns (or the cursor's).
    fn delete_selected_cols(&mut self) {
        let (r, c) = self.view.cursor;
        let cols = self.used().1;
        let sel = self.selection();
        let (c0, n) = if self.view.anchor.is_some() {
            (sel.c0, sel.cols())
        } else {
            (c, 1)
        };
        if c0 < cols {
            let n = n.min(cols - c0);
            self.model_op(|wb| wb.delete_cols(SHEET, c0, n));
        }
        self.deselect();
        self.move_to(r, c0, false);
    }

    /// Sort the rows by the cursor's column.
    fn sort(&mut self, descending: bool) -> Outcome {
        let c = self.view.cursor.1;
        if c >= self.used().1 {
            return Outcome::default();
        }
        let header = self.wb.header(SHEET);
        self.model_op(|wb| wb.sort_by_column(SHEET, c, descending, header));
        let dir = if descending {
            "descending"
        } else {
            "ascending"
        };
        Outcome::msg(format!("Sorted by column {} ({dir})", view::col_name(c)))
    }

    /// Undo (or redo) one history entry, putting the cursor where it
    /// happened.
    fn undo_redo(&mut self, undo: bool) -> Result<Outcome, Cow<'static, str>> {
        let entry = self.history.take(undo);
        let Some(entry) = entry else {
            let what = if undo { "undo" } else { "redo" };
            return Err(format!("No further {what} information").into());
        };
        let (pos, layout) = self.replay(&entry, undo);
        if let Some((pr, pc)) = pos {
            self.deselect();
            self.move_to(pr, pc, false);
        }
        self.history.replayed(entry, undo);
        Ok(Outcome {
            msg: None,
            persist_view: layout,
        })
    }

    /// Fit column `c` to its text: every row (`full`), or a sample plus the
    /// rows on screen.
    fn autofit(&mut self, c: usize, full: bool, env: &CmdEnv) {
        let rows = self.used().0;
        let w = if full {
            self.fit_width(c, 0..rows, env.char_w, env.max_fit)
        } else {
            let top = self.view.top_row();
            let visible = top..top + self.view.page_rows() + 1;
            let sample = 0..rows.min(AUTOFIT_SAMPLE);
            let rows_iter = sample.chain(visible.filter(|&x| x < rows));
            self.fit_width(c, rows_iter, env.char_w, env.max_fit)
        };
        self.resize(Axis::Cols, c, w);
    }

    /// Freeze panes, by rows: the rows above the cursor, or just row 1 when
    /// the cursor is on it. Again unfreezes.
    fn toggle_freeze(&mut self) -> Outcome {
        if self.view.frozen_rows > 0 {
            self.view.frozen_rows = 0;
            return Outcome::msg("Unfrozen");
        }
        // The rows above the cursor, within the data.
        let n = self.view.cursor.0.max(1).min(self.used().0.max(1));
        self.view.frozen_rows = n;
        self.view.scroll_y = 0.0;
        self.view.reveal_cursor();
        Outcome::msg(if n == 1 {
            "Froze row 1".to_string()
        } else {
            format!("Froze rows 1–{n}")
        })
    }

    /// Freeze panes, Excel's way: the rows above the cursor and the columns
    /// left of it, at once. Again (or with anything frozen) unfreezes both.
    fn freeze_panes(&mut self) -> Outcome {
        let v = &mut self.view;
        if v.frozen_rows > 0 || v.frozen_cols > 0 {
            v.frozen_rows = 0;
            v.frozen_cols = 0;
            return Outcome::msg("Unfrozen");
        }
        let (rows, cols) = self.used();
        let (r, c) = self.view.cursor;
        let (r, c) = (r.min(rows), c.min(cols));
        if r == 0 && c == 0 {
            return Outcome::msg("Move below or right of the cells to freeze");
        }
        let v = &mut self.view;
        v.frozen_rows = r;
        v.frozen_cols = c;
        v.scroll_x = 0.0;
        v.scroll_y = 0.0;
        v.reveal_cursor();
        let rows = match r {
            0 => None,
            1 => Some("row 1".to_string()),
            n => Some(format!("rows 1–{n}")),
        };
        let cols = match c {
            0 => None,
            1 => Some("column A".to_string()),
            n => Some(format!("columns A–{}", view::col_name(n - 1))),
        };
        let what: Vec<String> = rows.into_iter().chain(cols).collect();
        Outcome::msg(format!("Froze {}", what.join(" and ")))
    }

    /// Freeze column A, or unfreeze the frozen columns.
    fn freeze_first_column(&mut self) -> Outcome {
        let v = &mut self.view;
        if v.frozen_cols > 0 {
            v.frozen_cols = 0;
            return Outcome::msg("Unfroze columns");
        }
        v.frozen_cols = 1;
        v.scroll_x = 0.0;
        v.reveal_cursor();
        Outcome::msg("Froze column A")
    }

    /// Go to the next malformed row (wrapping).
    fn next_problem(&mut self) -> Outcome {
        let r = self.view.cursor.0;
        let problems = self.wb.problems(SHEET);
        let next = problems
            .iter()
            .copied()
            .find(|&p| p > r)
            .or_else(|| problems.first().copied());
        match next {
            Some(p) => {
                let n = problems.len();
                self.move_to(p, 0, false);
                Outcome::msg(format!("Malformed row {} ({n} total)", p + 1))
            }
            None => Outcome::msg("No malformed rows"),
        }
    }
}

/// `1234567.0` → `1,234,567`; keeps up to two decimals.
fn fmt_num(n: f64) -> String {
    if n.fract().abs() < 1e-9 {
        group_thousands(n)
    } else {
        let s = format!("{:.2}", n);
        let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
        let int: f64 = int.parse().unwrap_or(0.0);
        let sign = if n < 0.0 && int == 0.0 { "-" } else { "" };
        format!("{sign}{}.{frac}", group_thousands(int))
    }
}

/// `n` rounded to a whole number, grouped: `-1234567.0` → `-1,234,567`.
fn group_thousands(n: f64) -> String {
    let out = cellfmt::group_digits(&format!("{:.0}", n.abs()));
    if n < 0.0 { format!("-{out}") } else { out }
}

pub(super) use crate::util::content_hash as bytes_hash;

/// Painted geometry of one grid pane, reported by the element every frame so
/// mouse events can be hit-tested against what's actually on screen.
#[derive(Debug, Clone, Copy)]
pub(super) struct GridGeom {
    /// Top-left of the whole pane content (formula bar included).
    pub origin: Point<Pixels>,
    pub width: f32,
    pub height: f32,
    /// Height of the formula bar (0 when hidden).
    pub bar_h: f32,
    pub header_w: f32,
    pub header_h: f32,
    /// One monospace advance at the current zoom.
    pub char_w: f32,
    /// The formula bar's text: where it starts (from the pane's left), how
    /// far it's scrolled, and its font's advance (unzoomed chrome font).
    pub bar_text_x: f32,
    pub bar_shift: f32,
    pub bar_char_w: f32,
    /// How wide the formula bar's text area is.
    pub bar_text_w: f32,
    /// The scrollbars as painted (vertical, horizontal), when shown.
    pub vbar: Option<ScrollBar>,
    pub hbar: Option<ScrollBar>,
}

impl GridGeom {
    /// Top-left of the cells area (past bar and headers).
    pub fn cells_origin(&self) -> (f32, f32) {
        (
            f32::from(self.origin.x) + self.header_w,
            f32::from(self.origin.y) + self.bar_h + self.header_h,
        )
    }

    /// The formula bar's text area, from the pane's left.
    pub fn bar_text_span(&self) -> (f32, f32) {
        (self.bar_text_x, self.bar_text_x + self.bar_text_w)
    }

    /// The char index (into the bar's text) nearest `x` (from the pane's
    /// left), allowing for how far the text is scrolled.
    pub fn bar_char_at(&self, x: f32) -> usize {
        let rel = (x - self.bar_text_x + self.bar_shift).max(0.0);
        (rel / self.bar_char_w.max(1.0)).round() as usize
    }

    /// How far `x` lies past the bar's text area: negative to its left,
    /// positive to its right, zero over it.
    pub fn bar_overshoot(&self, x: f32) -> f32 {
        let (lo, hi) = self.bar_text_span();
        if x < lo {
            x - lo
        } else if x > hi {
            x - hi
        } else {
            0.0
        }
    }

    /// The scrollbar under `pos` (its band along the cells area's right or
    /// bottom edge), and where along it the point falls.
    pub fn bar_at(&self, pos: Point<Pixels>) -> Option<(Axis, ScrollBar, f32)> {
        let (x, y) = (f32::from(pos.x), f32::from(pos.y));
        let right = f32::from(self.origin.x) + self.width;
        let bottom = f32::from(self.origin.y) + self.height;
        let along =
            |b: &ScrollBar, at: f32| (b.track_start..b.track_start + b.track_len).contains(&at);
        if let Some(b) = self.vbar
            && (right - scrollbar::HOT_WIDTH..right).contains(&x)
            && along(&b, y)
        {
            return Some((Axis::Rows, b, y));
        }
        if let Some(b) = self.hbar
            && (bottom - scrollbar::HOT_WIDTH..bottom).contains(&y)
            && along(&b, x)
        {
            return Some((Axis::Cols, b, x));
        }
        None
    }
}

/// A mouse drag in progress on a grid pane.
#[derive(Debug, Clone, Copy)]
pub(super) enum GridDrag {
    /// Extending a cell/row/column selection.
    Select { pane: usize },
    /// Resizing a column or row: index, its start (screen px), and the live
    /// size (unzoomed) shown by the guide line.
    Resize {
        pane: usize,
        axis: Axis,
        idx: usize,
        start: f32,
        size: f64,
    },
    /// Selecting text in the formula bar: the pointer's last x (from the
    /// pane's left).
    BarText { pane: usize, x: f32 },
    /// Dragging a scrollbar thumb: grabbed `grab` px past its start. `bar`
    /// is the bar as it was on the press; its extent stays fixed until the
    /// release (see `sheets::grid::scrollbar`).
    Scroll {
        pane: usize,
        axis: Axis,
        grab: f32,
        bar: ScrollBar,
    },
}

/// Where a point in a grid pane landed.
#[derive(Debug, Clone, Copy, PartialEq)]
enum GridHit {
    NameBox,
    Bar { x: f32 },
    Corner,
    ColHeader(usize),
    ColBorder(usize),
    RowHeader(usize),
    RowBorder(usize),
    Cell(usize, usize),
}

fn sidecar_dir() -> PathBuf {
    crate::runtime::config_directory().join("grid-layouts")
}

fn load_sidecar(path: &Path, doc: &mut GridDoc) {
    if let Some(sc) = Sidecar::load_in(&sidecar_dir(), path) {
        doc.apply_sidecar(sc);
    }
}

fn store_sidecar(path: &Path, doc: &GridDoc) {
    doc.sidecar().store_in(&sidecar_dir(), path);
}

impl GridDoc {
    /// Apply view settings saved for this grid's file.
    pub(super) fn apply_sidecar(&mut self, sc: Sidecar) {
        for (i, w) in sc.cols {
            self.view.cols.set(i, w);
        }
        for (i, h) in sc.rows {
            self.view.rows.set(i, h);
        }
        if let Some(z) = sc.zoom {
            self.view.zoom = z.clamp(0.1, 4.0);
        }
        if let Some(h) = sc.header
            && h != self.wb.header(SHEET)
        {
            self.wb.set_header(SHEET, h);
        }
        self.view.frozen_rows = sc.freeze.unwrap_or(0);
        self.view.frozen_cols = sc.freeze_cols.unwrap_or(0);
        for c in sc.hidden_cols {
            self.view.cols.set_hidden(c, true);
        }
    }

    /// The view settings to save for this grid's file.
    fn sidecar(&self) -> Sidecar {
        Sidecar {
            cols: self.view.cols.overrides().collect(),
            rows: self.view.rows.overrides().collect(),
            zoom: ((self.view.zoom - 1.0).abs() > 1e-3).then_some(self.view.zoom),
            header: Some(self.wb.header(SHEET)),
            freeze: (self.view.frozen_rows > 0).then_some(self.view.frozen_rows),
            freeze_cols: (self.view.frozen_cols > 0).then_some(self.view.frozen_cols),
            hidden_cols: self.view.cols.hidden().collect(),
        }
    }
}

/// Lower-cased extension of `path`.
fn ext_of(path: &Path) -> Option<String> {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

impl Editor {
    // --- Lookup -------------------------------------------------------------------

    pub(super) fn grid_active(&self) -> bool {
        self.active.grid.is_some()
    }

    /// The active grid is editing a cell.
    pub(super) fn grid_editing(&self) -> bool {
        self.active
            .grid
            .as_ref()
            .is_some_and(|g| g.view.edit.is_some())
    }

    pub(super) fn grid_doc_named(&self, name: &str) -> Option<&GridDoc> {
        self.doc(name)?.grid.as_deref()
    }

    pub(super) fn grid_doc_named_mut(&mut self, name: &str) -> Option<&mut GridDoc> {
        self.doc_mut(name)?.grid.as_deref_mut()
    }

    /// The grid shown in pane `pane`, if it shows one.
    pub(super) fn pane_grid(&self, pane: usize) -> Option<&GridDoc> {
        let name = self.pane(pane)?.buffer.clone();
        self.grid_doc_named(&name)
    }

    pub(super) fn pane_grid_mut(&mut self, pane: usize) -> Option<&mut GridDoc> {
        let name = self.pane(pane)?.buffer.clone();
        self.grid_doc_named_mut(&name)
    }

    /// Report a grid pane's painted geometry (called by its element).
    pub(super) fn set_grid_geometry(&mut self, pane: usize, geom: GridGeom) {
        self.grid_ui.geom.insert(pane, geom);
        let (vw, vh) = (
            (geom.width - geom.header_w).max(1.0) as f64,
            (geom.height - geom.bar_h - geom.header_h).max(1.0) as f64,
        );
        if let Some(g) = self.pane_grid_mut(pane) {
            g.view.viewport = (vw, vh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fmt_num, group_thousands};

    #[test]
    fn number_formatting() {
        assert_eq!(group_thousands(1204.0), "1,204");
        assert_eq!(group_thousands(-1234567.0), "-1,234,567");
        assert_eq!(fmt_num(50.25), "50.25");
        assert_eq!(fmt_num(1234.5), "1,234.50");
        assert_eq!(fmt_num(12.0), "12");
        assert_eq!(fmt_num(-0.4), "-0.40");
        assert_eq!(fmt_num(-1234.5), "-1,234.50");
        assert_eq!(group_thousands(0.0), "0");
        assert_eq!(group_thousands(999.0), "999");
    }

    /// Several structural edits in one command carry the formatting along
    /// each edit once (the change log still holds the earlier ones).
    #[test]
    fn grouped_deletes_move_formats_once() {
        use super::*;
        let csv: String = (1..=7).map(|i| format!("{i}\n")).collect();
        let wb = sheets::grid::parse::parse_now(csv.into_bytes(), Some("csv")).unwrap();
        let mut g = GridDoc::new(wb, Some("csv".into()), 0, &Default::default());
        let bold = CellFmt {
            bold: true,
            ..CellFmt::default()
        };
        g.formats.set(5, 0, bold);
        g.grouped(|g| {
            for k in [4usize, 2] {
                g.model_op(|wb| wb.delete_rows(SHEET, k, 1));
            }
        });
        let at: Vec<_> = g.formats.positions().collect();
        assert_eq!(at, vec![(3, 0)]);
    }

    /// A grid over `csv`, with no editor around it.
    fn doc(csv: &str) -> super::GridDoc {
        let wb = sheets::grid::parse::parse_now(csv.as_bytes().to_vec(), Some("csv")).unwrap();
        super::GridDoc::new(wb, Some("csv".into()), 0, &Default::default())
    }

    fn column(g: &super::GridDoc, c: usize) -> Vec<String> {
        (0..g.used().0).map(|r| g.cell(r, c).to_string()).collect()
    }

    #[test]
    fn apply_sorts_and_undoes_without_an_editor() {
        use super::{CmdEnv, GridCmd, Outcome};
        let mut g = doc("n\n3\n1\n2\n");
        let env = CmdEnv::default();
        assert!(g.apply(GridCmd::Undo, &env).is_err(), "nothing to undo yet");
        let out = g.apply(GridCmd::SortAscending, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Sorted by column A (ascending)"));
        assert_eq!(column(&g, 0), ["n", "1", "2", "3"]);
        assert_eq!(g.apply(GridCmd::Undo, &env), Ok(Outcome::default()));
        assert_eq!(column(&g, 0), ["n", "3", "1", "2"]);
        g.apply(GridCmd::Redo, &env).unwrap();
        assert_eq!(column(&g, 0), ["n", "1", "2", "3"]);
    }

    #[test]
    fn apply_resizes_persist_the_view_and_undo_as_layout() {
        use super::{CmdEnv, GridCmd};
        let mut g = doc("a,b\n1,2\n");
        let env = CmdEnv::default();
        let before = g.view.cols.size(0);
        let out = g.apply(GridCmd::WidenColumn, &env).unwrap();
        assert!(out.persist_view);
        assert_eq!(g.view.cols.size(0), before + env.char_w);
        let undone = g.apply(GridCmd::Undo, &env).unwrap();
        assert!(undone.persist_view, "a size change undoes as layout");
        assert_eq!(g.view.cols.size(0), before);
    }

    #[test]
    fn apply_deletes_only_shown_rows_under_a_filter() {
        use super::{CmdEnv, GridCmd, RowFilter};
        let mut g = doc("k\na\nb\na\nb\n");
        g.filters.push(RowFilter::Rows {
            rows: vec![1, 3],
            label: "rows".into(),
        });
        g.apply_filters();
        // Select rows 2–5 (all the data), then delete: the hidden b's stay.
        g.move_to(1, 0, false);
        g.move_to(4, 0, true);
        g.apply(GridCmd::DeleteRow, &CmdEnv::default()).unwrap();
        assert_eq!(column(&g, 0), ["k", "b", "b"]);
        // …as one undo step.
        g.apply(GridCmd::Undo, &CmdEnv::default()).unwrap();
        assert_eq!(column(&g, 0), ["k", "a", "b", "a", "b"]);
    }

    /// Resizing a hidden column (a drag across a column selection that
    /// spans it) is recorded, and undo restores its stored size.
    #[test]
    fn resizing_a_hidden_column_undoes() {
        use super::{Axis, CmdEnv, GridCmd};
        let mut g = doc("a,b,c\n1,2,3\n");
        let default = g.view.cols.default;
        g.view.cols.set_hidden(1, true);
        g.resize(Axis::Cols, 1, 100.0);
        assert_eq!(g.view.cols.base(1), 100.0);
        g.apply(GridCmd::Undo, &CmdEnv::default()).unwrap();
        assert_eq!(g.view.cols.base(1), default);
    }

    #[test]
    fn apply_freeze_panes_and_first_column() {
        use super::{CmdEnv, GridCmd};
        let mut g = doc("a,b,c\n1,2,3\n4,5,6\n");
        let env = CmdEnv::default();
        let out = g.apply(GridCmd::FreezePanes, &env).unwrap();
        assert_eq!(
            out.msg.as_deref(),
            Some("Move below or right of the cells to freeze")
        );
        assert_eq!((g.view.frozen_rows, g.view.frozen_cols), (0, 0));
        g.view.cursor = (1, 2);
        let out = g.apply(GridCmd::FreezePanes, &env).unwrap();
        assert!(out.persist_view);
        assert_eq!(out.msg.as_deref(), Some("Froze row 1 and columns A–B"));
        assert_eq!((g.view.frozen_rows, g.view.frozen_cols), (1, 2));
        assert_eq!(g.sidecar().freeze_cols, Some(2));
        let out = g.apply(GridCmd::FreezePanes, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Unfrozen"));
        assert_eq!((g.view.frozen_rows, g.view.frozen_cols), (0, 0));
        assert_eq!(g.sidecar().freeze_cols, None);
        // Column only: the rows stay as they are.
        g.view.cursor = (0, 1);
        let out = g.apply(GridCmd::FreezePanes, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Froze column A"));
        assert_eq!((g.view.frozen_rows, g.view.frozen_cols), (0, 1));
        let out = g.apply(GridCmd::FreezeFirstColumn, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Unfroze columns"));
        assert_eq!(g.view.frozen_cols, 0);
        let out = g.apply(GridCmd::FreezeFirstColumn, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Froze column A"));
        assert_eq!(g.view.frozen_cols, 1);
        // A sidecar brings the columns back.
        let sc = g.sidecar();
        let mut h = doc("a,b,c\n1,2,3\n4,5,6\n");
        h.apply_sidecar(sc);
        assert_eq!(h.view.frozen_cols, 1);
    }

    #[test]
    fn apply_freeze_toggles_with_a_message() {
        use super::{CmdEnv, GridCmd};
        let mut g = doc("h\n1\n2\n3\n");
        let env = CmdEnv::default();
        g.move_to(2, 0, false);
        let out = g.apply(GridCmd::ToggleFreeze, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Froze rows 1–2"));
        assert!(out.persist_view);
        assert_eq!(g.view.frozen_rows, 2);
        let out = g.apply(GridCmd::ToggleFreeze, &env).unwrap();
        assert_eq!(out.msg.as_deref(), Some("Unfrozen"));
        assert_eq!(g.view.frozen_rows, 0);
    }
}
