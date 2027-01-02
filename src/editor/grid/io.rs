//! Grid file I/O: opening CSV/TSV/XLSX workbooks, background loading, saving, reverting, and `ge`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui::Context;

use super::super::*;
use super::*;
use sheets::grid::model::Workbook;
use sheets::grid::view::cell_name;

/// Strip an Emacs uniquify suffix (`<2>`, `<dir>`) from a buffer name so
/// extension checks work on uniquified/unsaved buffer names like `data.csv<2>`.
fn strip_buffer_uniquify_suffix(name: &str) -> &str {
    if name.ends_with('>')
        && let Some(idx) = name.rfind('<')
        && idx > 0
    {
        return &name[..idx];
    }
    name
}

impl Editor {
    // --- Opening ---------------------------------------------------------------

    /// Whether `path` should open as a grid (by `grid-extensions`).
    pub(in crate::editor) fn is_grid_path(&self, path: &Path) -> bool {
        ext_of(path).is_some_and(|e| self.grid_ui.extensions.contains(&e))
    }

    /// Whether `doc` is a delimited tabular file (CSV, TSV, TAB, PSV, DSV, SSV,
    /// or any non-`xlsx` extension in `grid-extensions`) or a toggleable grid
    /// buffer that can switch between raw text and `grid-mode` from the pane
    /// header button.
    pub(in crate::editor) fn doc_supports_grid_toggle(&self, doc: &Document) -> bool {
        if doc.remote.is_some() || doc.hex.is_some() {
            return false;
        }
        if let Some(g) = doc.grid.as_deref() {
            return !g.is_xlsx();
        }
        if doc.special.is_some() {
            return false;
        }
        if doc.grid_stash.is_some() {
            return true;
        }
        let ext = doc
            .path
            .as_deref()
            .and_then(ext_of)
            .or_else(|| ext_of(Path::new(strip_buffer_uniquify_suffix(&doc.name))));
        ext.is_some_and(|e| {
            e != "xlsx"
                && (matches!(e.as_str(), "csv" | "tsv" | "tab" | "psv" | "dsv" | "ssv")
                    || self.grid_ui.extensions.iter().any(|x| x == &e))
        })
    }

    /// Ask before opening a huge file as a grid (it all goes into memory).
    /// Returns true when the open was deferred to the confirm.
    pub(in crate::editor) fn grid_guard_large(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if meta.len() <= LARGE_FILE {
            return false;
        }
        let gb = meta.len() as f64 / (1024.0 * 1024.0 * 1024.0);
        self.open_confirm(
            &format!("{:.1} GB file — load it all as a grid?", gb),
            PendingAction::OpenLargeGrid(path.to_string_lossy().into_owned()),
            cx,
        );
        true
    }

    /// Install a grid buffer for `bytes` read from `path`. Small files parse
    /// right here; large ones show their first rows now and swap in the full
    /// workbook when the background parse lands.
    pub(in crate::editor) fn open_grid(
        &mut self,
        name: String,
        path: PathBuf,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        if self.switch_to_visiting(&super::buffers::file_identity(&path), cx) {
            return;
        }
        if self.active_workspace_host().is_remote() && !self.suppress_tab_group_shift {
            self.ensure_local_workspace(cx);
        }
        let ext = ext_of(&path);
        // Its sheets are open in buffers of their own: join that workbook.
        if ext.as_deref() == Some("xlsx") && self.grid_open_live_book(&path, cx) {
            return;
        }
        let name = self.unique_buffer_name(&name, &path);
        let hash = bytes_hash(&bytes);
        let total = bytes.len();
        let mut xlsx_lossy = Vec::new();
        let mut xlsx_sheets = Vec::new();
        let mut other_sheets = HashMap::new();
        let mut xlsx_text = Default::default();
        let mut xlsx_formats = Vec::new();
        let mut xlsx_rows = Vec::new();
        let mut book = None;
        let (wb, background) = if ext.as_deref() == Some("xlsx") {
            match super::xlsx::load(&bytes, 0, &self.grid_fn_names()) {
                Ok(l) => {
                    if l.sheets.len() > 1 {
                        book = Some(super::xlsx::BookStore::new(
                            l.sheets.clone(),
                            l.data,
                            Some(path.clone()),
                        ));
                    }
                    xlsx_lossy = l.lossy;
                    xlsx_sheets = l.sheets;
                    other_sheets = l.others;
                    xlsx_text = l.text_cells;
                    xlsx_formats = l.formats;
                    xlsx_rows = l.rows;
                    (l.wb, None)
                }
                Err(err) => {
                    self.echo(format!("Could not open {name}: {err}"), cx);
                    return;
                }
            }
        } else if total <= SYNC_PARSE_LIMIT {
            match sheets::grid::parse::parse_now(bytes, ext.as_deref()) {
                Ok(wb) => (wb, None),
                Err(err) => {
                    self.echo(format!("Could not open {name} as a grid: {err}"), cx);
                    return;
                }
            }
        } else {
            let prefix = sheets::grid::parse::parse_prefix(&bytes, ext.as_deref(), PREFIX_ROWS);
            (prefix, Some(bytes))
        };
        let mut grid = GridDoc::new(wb, ext.clone(), hash, &self.grid_ui.opts);
        grid.xlsx.lossy = xlsx_lossy;
        grid.xlsx.sheets = xlsx_sheets;
        grid.xlsx.other_sheets = other_sheets;
        grid.xlsx.text = xlsx_text;
        grid.xlsx.book = book;
        grid.apply_cell_layout(xlsx_formats, xlsx_rows);
        if grid.is_xlsx() {
            grid.rebuild_formulas();
        }
        load_sidecar(&path, &mut grid);
        if let Some(bytes) = background {
            let cancel = Arc::new(AtomicBool::new(false));
            let progress = Arc::new(AtomicUsize::new(0));
            grid.loading = Some(GridLoading {
                cancel: cancel.clone(),
                progress: progress.clone(),
                total,
                save_after: false,
            });
            self.spawn_grid_parse(name.clone(), bytes, ext, cancel, progress, cx);
        }
        let prev_empty =
            Self::is_untouched_empty_no_name(&self.active).then(|| self.active.name.clone());
        self.install_grid_doc(name.clone(), Some(path), grid, true, cx);
        self.clear_non_primary_if_active_primary();
        self.drop_unused_empty_no_name(prev_empty);
        let problems = self
            .active
            .grid
            .as_ref()
            .map_or(0, |g| g.wb.problems(SHEET).len());
        // An .xlsx opens quietly: what saving over it would drop is said
        // when a save is refused, and `g t` lists the other sheets.
        if problems > 0 {
            self.echo(
                format!("Visiting {name} — {problems} malformed rows (gp / C-c C-p to visit)"),
                cx,
            );
        } else {
            self.echo(format!("Visiting {name}"), cx);
        }
        self.run_hook("find-file-hook");
        self.reconcile_watches(cx);
        self.grid_after(cx);
        self.grid_fire_load();
    }

    /// Make `grid` the active buffer, `name` (visiting `path`, if any), and
    /// run its mode hooks — unlike other special buffers, a grid runs them
    /// (`grid-mode-hook`). With `keep_current`, the buffer shown now stays
    /// open behind it; otherwise the grid replaces it (a text buffer turned
    /// into a grid).
    pub(in crate::editor) fn install_grid_doc(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        grid: GridDoc,
        keep_current: bool,
        cx: &mut Context<Self>,
    ) {
        let mut doc = make_special_document(name, "grid-mode", "");
        let read_only = path
            .as_deref()
            .is_some_and(|p| p.exists() && !crate::save::writable(p));
        doc.path = path;
        doc.read_only = read_only;
        // Hooks see the buffer as it is (an imported table is unsaved).
        doc.modified = grid.modified();
        doc.grid = Some(Box::new(grid));
        doc.hooks_ran = false;
        if keep_current {
            let current = self.snapshot_active();
            self.inactive.push(current);
        }
        self.install_active(doc);
        self.run_mode_hooks_once(cx);
    }

    /// Install an already-built workbook as a new grid buffer that visits no
    /// file yet (`org-table-to-grid`); it counts as unsaved until written.
    pub(in crate::editor) fn open_grid_workbook(
        &mut self,
        name: String,
        wb: Workbook,
        cx: &mut Context<Self>,
    ) {
        let mut grid = GridDoc::new(wb, Some("csv".into()), 0, &self.grid_ui.opts);
        grid.save.failed = true;
        self.install_grid_doc(name, None, grid, true, cx);
        self.grid_after(cx);
        self.grid_fire_load();
    }

    /// Create and switch to a fresh empty spreadsheet grid buffer (`[Spreadsheet]`,
    /// `[Spreadsheet]<2>`, …) that is clean until edited and saves via Save As.
    pub(crate) fn new_grid_buffer(&mut self, cx: &mut Context<Self>) {
        let mut n = 1usize;
        let name = loop {
            let candidate = if n == 1 {
                "[Spreadsheet]".to_string()
            } else {
                format!("[Spreadsheet]<{n}>")
            };
            if !self.has_buffer(&candidate) {
                break candidate;
            }
            n += 1;
        };
        let wb = Workbook::from_cells("Sheet1", Vec::new());
        let grid = GridDoc::new(wb, Some("csv".into()), 0, &self.grid_ui.opts);
        self.install_grid_doc(name, None, grid, true, cx);
        self.grid_after(cx);
        self.grid_fire_load();
        cx.notify();
    }

    /// Parse `bytes` off the UI thread and swap the result into buffer `name`.
    fn spawn_grid_parse(
        &mut self,
        name: String,
        bytes: Vec<u8>,
        ext: Option<String>,
        cancel: Arc<AtomicBool>,
        progress: Arc<AtomicUsize>,
        cx: &mut Context<Self>,
    ) {
        let parse_cancel = cancel.clone();
        let task = cx.background_executor().spawn(async move {
            sheets::grid::parse::parse(bytes, ext.as_deref(), &parse_cancel, &progress)
        });
        // A ticking repaint so the "Loading… 45%" indicator moves.
        let ticker_cancel = cancel.clone();
        let tick_name = name.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                if ticker_cancel.load(Ordering::Relaxed) {
                    break;
                }
                let alive = this
                    .update(cx, |editor, cx| {
                        let loading = editor
                            .grid_doc_named(&tick_name)
                            .is_some_and(|g| g.loading.is_some());
                        if loading {
                            cx.notify();
                        }
                        loading
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |editor, cx| {
                editor.grid_load_finished(&name, &cancel, result, cx)
            })
            .ok();
        })
        .detach();
    }

    fn grid_load_finished(
        &mut self,
        name: &str,
        cancel: &Arc<AtomicBool>,
        result: Result<Workbook, sheets::grid::parse::ParseError>,
        cx: &mut Context<Self>,
    ) {
        let opts = self.grid_ui.opts.clone();
        let Some(grid) = self.grid_doc_named_mut(name) else {
            return; // killed meanwhile
        };
        // Only the load we started (a revert may have replaced it since).
        if !grid
            .loading
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(&l.cancel, cancel))
        {
            return;
        }
        let save_after = grid.loading.as_ref().is_some_and(|l| l.save_after);
        grid.loading = None;
        match result {
            Ok(mut wb) => {
                // Keep a header choice the user already made on the prefix.
                if wb.header(SHEET) != grid.wb.header(SHEET) {
                    let h = grid.wb.header(SHEET);
                    wb.set_header(SHEET, h);
                }
                grid.wb = wb;
                grid.replaced_workbook(&opts);
                grid.apply_filters();
                let rows = grid.wb.used_rows(SHEET);
                let problems = grid.wb.problems(SHEET).len();
                let mut msg = format!("Loaded {name} ({} rows)", group_thousands(rows as f64));
                if problems > 0 {
                    msg.push_str(&format!(" — {problems} malformed rows"));
                }
                self.echo(msg, cx);
                if save_after && self.active.name == name {
                    self.grid_save(cx);
                }
            }
            Err(err) => self.echo(format!("Loading {name} failed: {err}"), cx),
        }
        cx.notify();
    }

    /// `M-x grid-mode`: show the current text buffer as a grid (its current
    /// text, unsaved edits included).
    pub(in crate::editor) fn grid_mode_from_text(&mut self, cx: &mut Context<Self>) {
        if self.active.grid.is_some() {
            self.echo(
                "Already a grid — C-c C-t / grid-toggle-view switches to raw text",
                cx,
            );
            return;
        }
        let text = self.active.buffer.full_text();
        let ext = self
            .active
            .path
            .as_deref()
            .and_then(ext_of)
            .or_else(|| ext_of(Path::new(strip_buffer_uniquify_suffix(&self.active.name))));
        let modified = self.active.modified;
        match sheets::grid::parse::parse_now(text.into_bytes(), ext.as_deref()) {
            Ok(wb) => {
                let disk = self
                    .active
                    .path
                    .as_deref()
                    .and_then(|p| std::fs::read(p).ok())
                    .map_or(0, |b| bytes_hash(&b));
                let mut grid = GridDoc::new(wb, ext, disk, &self.grid_ui.opts);
                grid.save.failed = modified; // carry the unsaved state over
                if let Some(path) = &self.active.path {
                    load_sidecar(path, &mut grid);
                }
                // Back from the raw view: styling by column always returns;
                // formatting by cell only while the text is as it was (an
                // edit may have moved the cells).
                if let Some(stash) = self.active.grid_stash.take() {
                    grid.style = stash.style;
                    grid.choices = stash.choices;
                    if stash.text == self.active.buffer.full_text() {
                        grid.formats = stash.formats;
                    } else if !stash.formats.is_empty() {
                        self.echo(
                            "Cell formatting dropped: the text changed in the raw view",
                            cx,
                        );
                    }
                }
                let read_only = self.active.read_only;
                let (name, path) = (self.active.name.clone(), self.active.path.clone());
                self.install_grid_doc(name, path, grid, false, cx);
                self.active.read_only = read_only;
                self.grid_after(cx);
                self.grid_fire_load();
            }
            Err(err) => self.echo(format!("Not parseable as a grid: {err}"), cx),
        }
    }

    // --- Save / revert ---------------------------------------------------------

    /// `C-x C-s` on a grid: commit any open edit, serialize, write atomically.
    pub(in crate::editor) fn grid_save(&mut self, cx: &mut Context<Self>) {
        self.grid_commit_pending(cx);
        // A sheet of a workbook with several sheets saves them all.
        if let Some(book) = self.active_book()
            && book.borrow().saves_whole(self.active.path.is_some())
        {
            self.grid_save_book(&book, cx);
            return;
        }
        let Some(path) = self.active.path.clone() else {
            self.echo("Buffer is not visiting a file", cx);
            return;
        };
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        if let Some(l) = g.loading.as_mut() {
            l.save_after = true;
            self.echo("Saving after load completes…", cx);
            return;
        }
        if !g.xlsx.lossy.is_empty() {
            let what = g.xlsx.lossy.join(", ");
            self.echo(
                format!("Not saving over this file: it has {what}, which would be lost — :w copy.xlsx saves a copy"),
                cx,
            );
            return;
        }
        if g.csv_blocked() {
            // CSV can't store formulas or formatting: this save has to be a
            // Save As .xlsx.
            let what = g.csv_would_lose().unwrap_or("formulas");
            let target = path.with_extension("xlsx");
            self.open_minibuffer(
                &format!("CSV can't store {what} — save as (.xlsx): "),
                MinibufferPurpose::GridSaveAsXlsx,
                &target.to_string_lossy(),
                cx,
            );
            return;
        }
        let saving = self.active.name.clone();
        self.run_hook_blocking("before-save-hook", cx);
        // A hook may switch buffers: save the buffer the save was asked for.
        if self.active.name != saving {
            self.switch_to_buffer(&saving, cx);
            if self.active.name != saving {
                self.echo(
                    format!("Not saved: {saving} closed during before-save-hook"),
                    cx,
                );
                return;
            }
        }
        if self.active.path.as_deref() != Some(path.as_path()) {
            self.echo(
                format!("Not saved: {saving} changed files during before-save-hook"),
                cx,
            );
            return;
        }
        let Some(g) = self.active.grid.as_deref_mut() else {
            return;
        };
        if let Some(e) = g.encoding_error() {
            self.echo(format!("Not saved: {e}"), cx);
            return;
        }
        let pool = g.wb.pool().len();
        if pool > g.save.pool_baseline.saturating_mul(2) + 10_000 {
            g.wb.compact();
            g.save.pool_baseline = g.wb.pool().len();
        }
        let bytes = g.bytes();
        let rows = g.wb.used_rows(SHEET);
        // What's on disk until the write lands: a failed write restores it,
        // so external-change detection keeps comparing against the real file.
        let previous_hash = g.save.disk_hash;
        g.save.disk_hash = bytes_hash(&bytes);
        g.mark_saved();
        g.save.failed = false;
        self.active.modified = false;
        let name = self.active.name.clone();
        let ticket = crate::save::ticket(&path);
        // Until the result is handled, a quit waits for this save.
        let pending = crate::save::begin_pending();
        let write_path = path.clone();
        let write = cx
            .background_executor()
            .spawn(async move { crate::save::write_sequenced(&ticket, &write_path, &bytes) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            if result.is_err() {
                pending.failed();
            }
            this.update(cx, |editor, cx| match result {
                Ok(crate::save::SaveOutcome::Written) => {
                    editor.echo(
                        format!("Wrote {name} ({} rows)", group_thousands(rows as f64)),
                        cx,
                    );
                    editor.run_hook("after-save-hook");
                    editor.rewatch_file(&path, cx);
                }
                Ok(_) => {}
                Err(err) => {
                    if let Some(d) = editor.doc_mut(&name) {
                        d.modified = true;
                        if let Some(g) = d.grid.as_deref_mut() {
                            g.save.failed = true;
                            g.save.disk_hash = previous_hash;
                        }
                    }
                    editor.echo(format!("Save of {name} failed: {err}"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// `M-x revert-buffer` on a grid: re-read and re-parse the file (for a
    /// sheet buffer, its workbook's).
    pub(in crate::editor) fn grid_revert(&mut self, cx: &mut Context<Self>) {
        let source = self
            .active
            .grid
            .as_deref()
            .and_then(|g| g.xlsx.source.clone());
        let Some(path) = self.active.path.clone().or(source) else {
            return;
        };
        let name = self.active.name.clone();
        let stamp = crate::save::stamp(&path);
        match std::fs::read(&path).map_err(|e| e.to_string()) {
            Ok(bytes) => match self.grid_reload(None, bytes.clone(), cx) {
                Ok(()) => {
                    crate::save::note_synced(&path, stamp, &bytes);
                    self.echo(format!("Reverted {name}"), cx)
                }
                Err(err) => self.echo(format!("Revert failed: {err} ({name} kept as it was)"), cx),
            },
            Err(err) => self.echo(format!("Revert failed: {err}"), cx),
        }
    }

    /// Replace a grid's contents with `bytes`, the file as it is now. The
    /// file is parsed first: one that won't parse leaves the buffer as it
    /// was (contents, undo history, saved state) and returns why.
    fn grid_reload(
        &mut self,
        inactive: Option<usize>,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        enum Parsed {
            Xlsx(Box<super::xlsx::Loaded>),
            Csv(Box<Workbook>),
            /// Too big to parse here: a prefix now, the rest in the background.
            Big,
        }
        let hash = bytes_hash(&bytes);
        let total = bytes.len();
        let opts = self.grid_ui.opts.clone();
        let doc = match inactive {
            None => &self.active,
            Some(i) => &self.inactive[i],
        };
        let name = doc.name.clone();
        let Some(g) = doc.grid.as_deref() else {
            return Ok(());
        };
        let ext = g.ext.clone();
        let parsed = if ext.as_deref() == Some("xlsx") {
            Parsed::Xlsx(Box::new(super::xlsx::load(
                &bytes,
                g.xlsx.sheet,
                &self.grid_fn_names(),
            )?))
        } else if total <= SYNC_PARSE_LIMIT {
            Parsed::Csv(Box::new(
                sheets::grid::parse::parse_now(bytes.clone(), ext.as_deref())
                    .map_err(|e| e.to_string())?,
            ))
        } else {
            Parsed::Big
        };
        let doc = match inactive {
            None => &mut self.active,
            Some(i) => &mut self.inactive[i],
        };
        let workbook = doc.path.clone();
        let Some(g) = doc.grid.as_deref_mut() else {
            return Ok(());
        };
        g.view.edit = None;
        g.history.clear();
        g.save.disk_hash = hash;
        g.save.failed = false;
        let mut background = None;
        let mut formats = Vec::new();
        let mut rows = Vec::new();
        match parsed {
            Parsed::Xlsx(l) => {
                // The workbook as the file has it now, for every sheet.
                match &g.xlsx.book {
                    Some(book) => {
                        let fresh = super::xlsx::BookStore::new(
                            l.sheets.clone(),
                            l.data,
                            book.borrow().path.clone(),
                        );
                        book.swap(&fresh);
                    }
                    None if l.sheets.len() > 1 => {
                        g.xlsx.book = Some(super::xlsx::BookStore::new(
                            l.sheets.clone(),
                            l.data,
                            workbook.or_else(|| g.xlsx.source.clone()),
                        ));
                    }
                    None => {}
                }
                g.wb = l.wb;
                g.xlsx.lossy = l.lossy;
                g.xlsx.sheets = l.sheets;
                g.xlsx.other_sheets = l.others;
                g.xlsx.text = l.text_cells;
                g.xlsx.sheet_published = None;
                formats = l.formats;
                rows = l.rows;
                if let Some(old) = g.loading.take() {
                    old.cancel.store(true, Ordering::Relaxed);
                }
            }
            Parsed::Csv(wb) => {
                g.wb = *wb;
                if let Some(old) = g.loading.take() {
                    old.cancel.store(true, Ordering::Relaxed);
                }
            }
            Parsed::Big => {
                g.wb = sheets::grid::parse::parse_prefix(&bytes, ext.as_deref(), PREFIX_ROWS);
                let cancel = Arc::new(AtomicBool::new(false));
                let progress = Arc::new(AtomicUsize::new(0));
                // A save requested during the previous load still applies.
                let save_after = g.loading.as_ref().is_some_and(|l| l.save_after);
                if let Some(old) = g.loading.replace(GridLoading {
                    cancel: cancel.clone(),
                    progress: progress.clone(),
                    total,
                    save_after,
                }) {
                    old.cancel.store(true, Ordering::Relaxed);
                }
                background = Some((cancel, progress));
            }
        }
        g.replaced_workbook(&opts);
        // After `replaced_workbook`, which drops the old formatting.
        g.apply_cell_layout(formats, rows);
        g.apply_filters();
        doc.modified = false;
        if let Some((cancel, progress)) = background {
            self.spawn_grid_parse(name, bytes, ext, cancel, progress, cx);
        }
        self.grid_after(cx);
        Ok(())
    }

    /// Auto-revert for grids showing `path` (called from the file watcher):
    /// the grid visiting it, and the sheet buffers of a workbook. Returns
    /// whether any grid shows it (handled either way).
    pub(in crate::editor) fn grid_auto_revert(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let id = super::buffers::file_identity(path);
        let shows = |d: &Document| {
            d.grid.as_deref().is_some_and(|g| {
                d.path
                    .as_deref()
                    .or(g.xlsx.source.as_deref())
                    .is_some_and(|p| p == path || super::buffers::file_identity(p) == id)
            })
        };
        let targets: Vec<Option<usize>> = std::iter::once(None)
            .filter(|_| shows(&self.active))
            .chain(
                self.inactive
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| shows(d))
                    .map(|(i, _)| Some(i)),
            )
            .collect();
        if targets.is_empty() {
            return false;
        }
        let stamp = crate::save::stamp(path);
        let Ok(bytes) = std::fs::read(path) else {
            return true;
        };
        let hash = bytes_hash(&bytes);
        let mut reverted = Vec::new();
        // Whether some buffer kept contents that differ from the file: then
        // the file is still a change a save of it would overwrite.
        let mut kept = false;
        for target in targets {
            let doc = match target {
                None => &self.active,
                Some(i) => &self.inactive[i],
            };
            let Some(g) = doc.grid.as_deref() else {
                continue;
            };
            let name = doc.name.clone();
            // A sheet buffer has no disk hash of its own: it reloads
            // whenever the workbook really changed.
            if g.save.disk_hash == hash {
                continue; // our own save, or no real change
            }
            if g.modified() || g.view.edit.is_some() {
                kept = true;
                self.echo(format!("{name} changed on disk (unsaved edits kept)"), cx);
                continue;
            }
            match self.grid_reload(target, bytes.clone(), cx) {
                Ok(()) => reverted.push((target, name)),
                Err(err) => {
                    kept = true;
                    self.echo(format!("{name} changed on disk but won't load: {err}"), cx)
                }
            }
        }
        if !kept {
            crate::save::note_synced(path, stamp, &bytes);
        }
        if !reverted.is_empty() {
            let names: Vec<&str> = reverted.iter().map(|(_, n)| n.as_str()).collect();
            self.echo(
                format!("Reverted {} (changed on disk)", names.join(", ")),
                cx,
            );
            // The workbook's open sheets read each other's new values.
            let slots = reverted.into_iter().map(|(t, _)| t).collect();
            self.grid_sync_sheets_from(slots, cx);
        }
        true
    }

    /// `grid-view-as-text` (and the grid half of `grid-toggle-view`): turn
    /// this buffer into a plain text buffer over the same file, in place —
    /// same name, same file, unsaved changes carried over (as text). Undo
    /// history doesn't survive the switch in either direction.
    pub(in crate::editor) fn grid_view_as_text(&mut self, cx: &mut Context<Self>) {
        self.grid_commit_pending(cx);
        let Some(g) = self.active.grid.as_deref() else {
            return;
        };
        if g.formulas.formula_count() > 0 || g.is_xlsx() {
            self.echo(
                "No raw text view for a grid with formulas or an .xlsx (its text form would lose them)",
                cx,
            );
            return;
        }
        if g.loading.is_some() {
            self.echo("Still loading — switch views once it finishes", cx);
            return;
        }
        // A text buffer saves UTF-8; a UTF-16 / Windows-1252 file would come
        // back re-encoded, so those stay grid-only.
        if g.wb.dialect().encoding != sheets::grid::dialect::Encoding::Utf8 {
            self.echo(
                "Raw view needs a UTF-8 file (this one is re-encoded on save only by the grid)",
                cx,
            );
            return;
        }
        let Ok(text) = String::from_utf8(g.bytes()) else {
            self.echo("Raw view needs valid UTF-8", cx);
            return;
        };
        let modified = g.modified();
        let stash = GridStash {
            text: text.clone(),
            formats: g.formats.clone(),
            style: g.style.clone(),
            choices: g.choices.clone(),
        };
        let read_only = self.active.read_only;
        let (name, path) = (self.active.name.clone(), self.active.path.clone());
        let mut doc = make_document(name, path, &text);
        doc.modes.push(crate::mode::Mode::new("grid-text-mode"));
        doc.modified = modified;
        doc.read_only = read_only;
        doc.grid_stash = Some(Box::new(stash));
        self.install_active(doc);
        self.parse_full();
        self.move_to(0, cx);
        self.set_mode_line_slot("grid".into(), String::new());
        self.echo(
            "Raw text view (C-c C-t or M-x grid-toggle-view for the grid)",
            cx,
        );
    }

    // --- `ge`: edit a cell in a full buffer -----------------------------------

    pub(super) fn grid_cell_popup_open(&mut self, cx: &mut Context<Self>) {
        self.grid_commit_pending(cx);
        let Some(g) = self.active.grid.as_deref() else {
            return;
        };
        let (r, c) = g.view.cursor;
        let text = g.source(r, c).to_string();
        let grid_name = self.active.name.clone();
        let name = format!("*cell {}*", cell_name(r, c));
        let mut doc = make_document(name.clone(), None, &text);
        doc.modes
            .push(crate::mode::Mode::new("grid-cell-edit-mode"));
        let current = self.snapshot_active();
        self.inactive.retain(|d| d.name != name);
        self.inactive.push(current);
        self.install_active(doc);
        self.grid_ui.cell_popup = Some(CellPopup {
            buffer: name,
            grid: grid_name,
            row: r,
            col: c,
        });
        self.move_to(self.active.buffer.len(), cx);
        self.echo(
            "Edit the cell; C-c C-c to save it back, C-c C-k to cancel",
            cx,
        );
    }

    pub(super) fn grid_cell_popup_finish(&mut self, commit: bool, cx: &mut Context<Self>) {
        let Some(CellPopup {
            buffer: popup,
            grid: grid_name,
            row: r,
            col: c,
        }) = self.grid_ui.cell_popup.clone()
        else {
            self.echo("Not editing a cell", cx);
            return;
        };
        if self.active.name != popup {
            self.switch_to_buffer(&popup, cx);
        }
        let text = self.active.buffer.full_text();
        self.grid_ui.cell_popup = None;
        self.switch_to_buffer(&grid_name, cx);
        self.kill_buffer_named(&popup, cx);
        if commit && self.active.name != grid_name {
            self.echo(format!("Not written: {grid_name} is no longer open"), cx);
            return;
        }
        if commit && let Some(g) = self.active.grid.as_deref_mut() {
            g.set_cells_tracked(&[(r, c, text)]);
            g.move_to(r, c, false);
        }
        self.grid_after(cx);
    }
}
