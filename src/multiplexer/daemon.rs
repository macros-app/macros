//! Phase 6 — Headless Daemon Mode (`macros --serve`).
//!
//! Runs a UI-free [`SessionCore`] backed by [`MultiplexerServer`] without initializing
//! GPUI or opening any OS window — works on headless Linux/macOS/Windows
//! servers, containers, and SSH boxes!
//!
//! Supports both `--tailscale` (pure-Rust Tailscale device node with browser
//! login or `--auth-key`, automatic `*.ts.net` HTTPS cert, `owner-only` ACL)
//! and `--local-https` (self-signed TLS + SHA-256 fingerprint + pairing URI).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::buffer::Buffer;
use crate::multiplexer::config::{AuthPolicyKind, TransportMode, load_config};
use crate::multiplexer::ot::{RevisionLog, apply_edits_to_buffer};
use crate::multiplexer::protocol::{
    BufferSummary, ClientMsg, DecorationState, ErrorCode, GridAppliedDelta, GridMeta, GridMutation,
    GridSheetMeta, GridViewportData, ServerMsg, TextMeta, UploadResponse, ViewportHint,
    WireCellStyle, WireGridCell, WireTermDelta, WireTermImagePlacement, WireTermNotificationKind,
    WireTermPromptMark, WireTermRow, WireTermSearchMatch, WireTermSnapshot,
};
use crate::multiplexer::server::{
    MultiplexerBackend, MultiplexerHub, MultiplexerServer, new_session_id,
};
use crate::multiplexer::term_wire::{
    TerminalResizeTracker, build_wire_term_snapshot, diff_term_rows, snapshot_rows_and_marks,
    wire_link_from_term_target, wire_mouse_to_rustty,
};
use crate::multiplexer::tokens::PairedTokenStore;
use crate::multiplexer::transport::local_https::LocalHttpsTransport;
use crate::multiplexer::transport::tailnet::{TailnetConfig, TailnetTransport};
use crate::multiplexer::transport::{AuthPolicy, MultiplexerTransport, TransportStatus};
use crate::multiplexer::{
    AUTO_HIGHLIGHT_MAX_BYTES, MAX_REQUEST_HIGHLIGHT_BYTES, build_syntax_highlights_from_parts,
};
use crate::multiplexer::{
    AccessLevel, BufferId, BufferKind, ClientId, DEFAULT_EXCLUDE_PATTERNS, HOST_CLIENT_ID,
    MAX_EDIT_BYTES, PeerPermissions, TerminalResizePolicy, is_excluded_buffer,
    multiplexer_state_dir, random_hex,
};

static DAEMON_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_daemon_signal(_sig: libc::c_int) {
    DAEMON_STOP.store(true, Ordering::SeqCst);
}

fn install_daemon_signal_handlers() {
    DAEMON_STOP.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    // SAFETY: `on_daemon_signal` only calls an async-signal-safe atomic store.
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_daemon_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_daemon_signal as *const () as libc::sighandler_t,
        );
    }
}

/// Maximum file size the headless daemon will load into memory (64 MiB).
const MAX_DAEMON_FILE_BYTES: u64 = 64 << 20;

/// Resolve a path relative to `cwd` and canonicalize either the file itself or
/// its existing parent directory so symlinked/relative paths (`..`) cannot
/// bypass sensitive exclusion patterns.
fn resolve_canonical_path(cwd: &str, path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        PathBuf::from(cwd).join(path)
    };
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    abs
}

/// Read a regular file with a 64 MiB cap (rejects directories, FIFOs, devices).
fn read_daemon_file_checked(abs: &Path) -> Result<Vec<u8>, String> {
    if !abs.exists() {
        return Ok(Vec::new());
    }
    let meta = std::fs::metadata(abs).map_err(|e| format!("stat {}: {e}", abs.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "refusing to open non-regular file {}",
            abs.display()
        ));
    }
    if meta.len() > MAX_DAEMON_FILE_BYTES {
        return Err(format!(
            "file {} exceeds {} MiB limit",
            abs.display(),
            MAX_DAEMON_FILE_BYTES >> 20
        ));
    }
    std::fs::read(abs).map_err(|e| format!("read {}: {e}", abs.display()))
}

/// Atomically save a user file via temp file + rename in the same directory.
fn write_file_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let suffix = random_hex(6).unwrap_or_else(|_| format!("{}", std::process::id()));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("macros-save");
    let tmp = path.with_file_name(format!(".{file_name}.{suffix}.tmp"));
    let existing_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("create temp for {}: {e}", path.display()))?;
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", path.display()));
    }
    drop(f);
    if let Some(perms) = existing_perms {
        let _ = std::fs::set_permissions(&tmp, perms);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename {}: {e}", path.display()));
    }
    Ok(())
}

/// Minimum shell command duration (in seconds) before the headless daemon emits
/// a `CommandFinished` multiplexer `TermNotification` (mirrors desktop's default
/// `terminal-notify-min-seconds`).
const DAEMON_TERM_NOTIFY_MIN_SECS: u64 = 10;

/// One live PTY terminal owned by [`SessionCore`] (powered by pure-Rust `rustty`).
pub struct HeadlessTerminal {
    pub session: Arc<rustty::TerminalSession>,
    pub _observation: rustty::TerminalObservation,
    pub auto_rename: bool,
    pub launched_executable: String,
    pub launched_args: Vec<String>,
    pub is_shell_launch: bool,
    pub foreground_args: Vec<String>,
    pub last_command: Option<String>,
    pub last_command_from_shell: bool,
    pub command_running: bool,
    pub command_started_at: Option<std::time::Instant>,
    pub current_command_reported: bool,
    pub agent_prompt: crate::terminal_name::AgentPromptTracker,
    pub agent_uses_osc99: bool,
    pub wire_notified_since_input: bool,
    pub last_fg_poll: Option<std::time::Instant>,
    pub title: String,
    pub cwd: Option<String>,
    pub exited: bool,
    pub last_rows: Option<Vec<WireTermRow>>,
    pub last_prompt_marks: Vec<(usize, WireTermPromptMark)>,
    pub last_images: Vec<WireTermImagePlacement>,
    pub resize_tracker: TerminalResizeTracker,
}

impl HeadlessTerminal {
    fn refresh_foreground_args(&mut self, force: bool) {
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
        if self.exited {
            return;
        }
        let now = std::time::Instant::now();
        if !force
            && self
                .last_fg_poll
                .is_some_and(|prev| now.duration_since(prev) < POLL_INTERVAL)
        {
            return;
        }
        self.last_fg_poll = Some(now);
        self.foreground_args = self.session.foreground_process_args();
        self.record_foreground_command();
        self.sync_active_agent();
    }

    fn record_foreground_command(&mut self) {
        if self.last_command_from_shell {
            return;
        }
        if let Some(cmd) = crate::terminal_name::format_foreground_command(&self.foreground_args) {
            self.last_command = Some(cmd);
            self.last_command_from_shell = false;
        }
    }

    fn name_input(&self) -> crate::terminal_name::TerminalNameInput<'_> {
        let cwd = self.cwd.as_deref().map(Path::new);
        crate::terminal_name::TerminalNameInput {
            launched_executable: &self.launched_executable,
            launched_args: &self.launched_args,
            is_shell_launch: self.is_shell_launch,
            foreground_args: &self.foreground_args,
            title: &self.title,
            last_command: self.last_command.as_deref(),
            last_agent_command: self.agent_prompt.last_command(),
            command_running: self.command_running && self.current_command_reported,
            cwd,
        }
    }

    fn sync_active_agent(&mut self) {
        let prev = self.agent_prompt.active_agent();
        let agent = crate::terminal_name::detect_active_agent(&self.name_input());
        self.agent_prompt.sync_agent(agent);
        if agent != prev {
            let returned_to_shell = agent.is_none()
                && crate::terminal_name::is_interactive_shell_args(&self.foreground_args);
            let switched_agent = prev.is_some() && agent.is_some();
            if returned_to_shell || switched_agent {
                self.agent_uses_osc99 = false;
            }
        }
    }

    fn record_input_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        self.wire_notified_since_input = false;
        self.agent_prompt.record_input_bytes(bytes)
    }

    fn record_paste_text(&mut self, text: &str) {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        self.wire_notified_since_input = false;
        self.agent_prompt.record_paste(text);
    }

    fn desired_name(&self) -> String {
        crate::terminal_name::format_terminal_name(self.name_input())
    }
}

fn maybe_rename_terminal_locked(core: &mut SessionCore, buf_id: BufferId) -> Option<BufferSummary> {
    let (current, desired) = core.docs.get(&buf_id).and_then(|d| {
        let t = d.terminal.as_ref()?;
        t.auto_rename.then(|| (d.name.clone(), t.desired_name()))
    })?;
    let target = crate::terminal_name::unique_terminal_name(&desired, Some(&current), |cand| {
        core.docs
            .iter()
            .any(|(&id, d)| id != buf_id && d.name == cand)
    });
    if target == current {
        return None;
    }
    let doc = core.docs.get_mut(&buf_id)?;
    doc.name = target;
    Some(SessionCore::summary_of(doc))
}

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
    fn from_csv(bytes: &[u8], ext: &str) -> Self {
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

    fn from_xlsx(bytes: &[u8]) -> Result<Self, String> {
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

    fn rebuild_all_formulas(&mut self) {
        let others = self.other_values.clone();
        for s in &mut self.sheets {
            let src = sheets::WorkbookSource::with_other_sheets(&s.wb, 0, &others);
            s.formulas.rebuild(&src);
            s.formulas.recalc(&src, None);
        }
    }

    fn recalc_sheet(&mut self, idx: usize, changed: &[(usize, usize)], structural: bool) {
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

    fn meta(&self, modified: bool, read_only: bool) -> GridMeta {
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

    fn wire_cell(&self, sheet: usize, row: usize, col: usize) -> WireGridCell {
        let s = &self.sheets[sheet];
        let raw_stored = s.wb.cell(0, row, col);
        let raw_shown = sheets::formula::engine::display_text(raw_stored);
        let display = if let Some(shown) = s.formulas.shown(row, col) {
            shown.to_string()
        } else if let Some(val) = s.formulas.result(row, col) {
            val.to_string()
        } else {
            raw_shown.to_string()
        };
        let raw = (display != raw_shown).then(|| raw_shown.to_string());
        let f = s.formats.get(row, col);
        let style = (f != sheets::grid::cellfmt::CellFmt::default()).then(|| WireCellStyle {
            bold: f.bold,
            fg: f.text.and_then(|i| {
                sheets::grid::cellfmt::ARGB
                    .get(i as usize)
                    .map(|&c| c & 0x00FF_FFFF)
            }),
            bg: f.fill.and_then(|i| {
                sheets::grid::cellfmt::ARGB
                    .get(i as usize)
                    .map(|&c| c & 0x00FF_FFFF)
            }),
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

    fn viewport_data(
        &self,
        sheet: usize,
        row_start: usize,
        row_end: usize,
        col_start: usize,
        col_end: usize,
    ) -> GridViewportData {
        let sheet = sheet.min(self.sheets.len().saturating_sub(1));
        let s = &self.sheets[sheet];
        let used_r = s.wb.used_rows(0);
        let used_c = s.wb.used_cols(0);
        let r_end = row_end.min(row_start.saturating_add(500)).min(used_r);
        let c_end = col_end.min(col_start.saturating_add(128)).min(used_c);
        let mut cells = Vec::new();
        for r in row_start..r_end {
            for c in col_start..c_end {
                let cell = self.wire_cell(sheet, r, c);
                if !cell.display.is_empty() || cell.raw.is_some() || cell.style.is_some() {
                    cells.push(cell);
                }
            }
        }
        GridViewportData {
            sheet,
            row_start,
            row_end: r_end,
            col_start,
            col_end: c_end,
            cells,
        }
    }

    fn to_save_bytes(&self) -> Result<Vec<u8>, String> {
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

fn is_grid_extension(path: &Path) -> Option<&'static str> {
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

fn snapshot_headless_terminal(
    term: &HeadlessTerminal,
    blobs: &mut HashMap<String, Vec<u8>>,
) -> WireTermSnapshot {
    let snap = term.session.snapshot();
    let mut register = |sha: String, png: Vec<u8>| {
        if blobs.len() > 64 {
            blobs.clear();
        }
        blobs.entry(sha).or_insert(png);
    };
    build_wire_term_snapshot(
        &snap,
        term.title.clone(),
        term.exited,
        term.cwd.clone(),
        &mut register,
    )
}

/// One headless buffer managed by [`SessionCore`].
pub struct HeadlessDoc {
    pub id: BufferId,
    pub name: String,
    pub path: Option<PathBuf>,
    pub kind: BufferKind,
    pub buffer: Buffer,
    pub hex_bytes: Option<Vec<u8>>,
    pub grid: Option<Box<HeadlessGrid>>,
    pub terminal: Option<HeadlessTerminal>,
    pub major_mode: String,
    pub modified: bool,
    pub read_only: bool,
    pub rev_log: RevisionLog,
    pub highlighter: Option<(String, highlights::Highlighter)>,
}

fn build_daemon_highlighter(
    path: Option<&Path>,
    name: &str,
    major_mode: &str,
    buffer: &Buffer,
) -> Option<(String, highlights::Highlighter)> {
    let lang = path
        .and_then(highlights::language_for_path)
        .or_else(|| highlights::language_for_path(Path::new(name)))
        .or_else(
            || match major_mode.strip_suffix("-mode").unwrap_or(major_mode) {
                "fundamental" | "text" | "prose" | "writer" | "" => None,
                "macros-steel" | "steel" => Some("scheme"),
                other => Some(other),
            },
        )?;
    let mut hl = highlights::Highlighter::for_language(lang)?;
    hl.set_text(buffer.rope());
    Some((lang.to_string(), hl))
}

fn build_daemon_syntax_highlights(
    doc: &HeadlessDoc,
    rev: u64,
    start_byte: usize,
    end_byte: usize,
) -> ServerMsg {
    let (lang, hl) = match &doc.highlighter {
        Some((lang, hl)) => (Some(lang.clone()), Some(hl)),
        None => (None, None),
    };
    build_syntax_highlights_from_parts(doc.id, rev, &doc.buffer, hl, lang, start_byte, end_byte)
}

/// UI-free session container holding open buffers, OT revision logs, and file I/O.
pub struct SessionCore {
    pub session_id: String,
    pub host_name: String,
    pub cwd: String,
    pub exclude_patterns: Vec<String>,
    pub resize_policy: TerminalResizePolicy,
    pub docs: HashMap<BufferId, HeadlessDoc>,
    pub blobs: HashMap<String, Vec<u8>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub uploads_dir_override: Option<PathBuf>,
    next_id: BufferId,
}

impl SessionCore {
    pub fn new(host_name: String, cwd: String) -> Self {
        let mut core = Self {
            session_id: new_session_id(),
            host_name,
            cwd,
            exclude_patterns: DEFAULT_EXCLUDE_PATTERNS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            resize_policy: TerminalResizePolicy::Active,
            docs: HashMap::new(),
            blobs: HashMap::new(),
            uploads_dir_override: None,
            next_id: 1,
        };
        core.add_text_buffer("*scratch*".into(), None, String::new(), "fundamental");
        core
    }

    pub fn add_text_buffer(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        contents: String,
        major_mode: &str,
    ) -> BufferId {
        let id = self.next_id;
        self.next_id += 1;
        let buffer = Buffer::new(&contents);
        let highlighter = build_daemon_highlighter(path.as_deref(), &name, major_mode, &buffer);
        self.docs.insert(
            id,
            HeadlessDoc {
                id,
                name,
                path,
                kind: BufferKind::Text,
                buffer,
                hex_bytes: None,
                grid: None,
                terminal: None,
                major_mode: major_mode.to_string(),
                modified: false,
                read_only: false,
                rev_log: RevisionLog::new(0),
                highlighter,
            },
        );
        id
    }

    /// Spawn a live `rustty` terminal buffer inside a shared headless [`SessionCore`],
    /// broadcasting dirty-row deltas (`TermOutput`) to subscribed multiplexer clients.
    pub fn spawn_terminal(
        core_arc: &Arc<Mutex<SessionCore>>,
        hub: &Arc<MultiplexerHub>,
        name: String,
        command: Option<rustty::ShellCommand>,
        cols: usize,
        rows: usize,
    ) -> Result<BufferId, String> {
        let (buf_id, cwd) = {
            let mut core = core_arc.lock().unwrap();
            let id = core.next_id;
            core.next_id += 1;
            (id, core.cwd.clone())
        };
        let cfg = rustty::TerminalConfiguration {
            cols: cols.max(1),
            rows: rows.max(1),
            max_scrollback: 10_000,
            term: "xterm-256color".into(),
            term_program: "Macros".into(),
            term_program_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        let session = Arc::new(rustty::TerminalSession::new(cfg));
        let core_weak = Arc::downgrade(core_arc);
        let hub_bg = hub.clone();
        let obs = session.add_observer(move |ev| {
            let Some(core_strong) = core_weak.upgrade() else {
                return;
            };
            let (broadcast, renamed_summary, status_summary, notif_msg) = {
                let mut core = core_strong.lock().unwrap();
                let mut new_blobs: HashMap<String, Vec<u8>> = HashMap::new();
                let mut check_rename = false;
                let mut status_changed = false;
                let mut notif_msg: Option<ServerMsg> = None;
                let mut status_summary: Option<BufferSummary> = None;
                let msg = {
                    let Some(doc) = core.docs.get_mut(&buf_id) else {
                        return;
                    };
                    let Some(term) = doc.terminal.as_mut() else {
                        return;
                    };
                    match ev {
                        rustty::TerminalEvent::TitleChanged(t) => {
                            term.title = t;
                            term.refresh_foreground_args(true);
                            check_rename = true;
                        }
                        rustty::TerminalEvent::WorkingDirectoryChanged(dir) => {
                            term.cwd = Some(dir);
                            check_rename = true;
                        }
                        rustty::TerminalEvent::CommandChanged(cmd) => {
                            if !cmd.trim().is_empty() {
                                term.last_command = Some(cmd);
                                term.last_command_from_shell = true;
                                term.command_running = true;
                                term.current_command_reported = true;
                                check_rename = true;
                            }
                        }
                        rustty::TerminalEvent::PromptEvent { mark, .. } => match mark {
                            rustty::PromptMark::CommandExecuted => {
                                let was_running = term.command_running;
                                term.command_running = true;
                                term.command_started_at = Some(std::time::Instant::now());
                                term.wire_notified_since_input = false;
                                term.refresh_foreground_args(true);
                                check_rename = true;
                                if !was_running {
                                    status_changed = true;
                                }
                            }
                            rustty::PromptMark::CommandFinished { exit_code } => {
                                let was_running = term.command_running;
                                let elapsed = term.command_started_at.take().map(|t| t.elapsed());
                                term.command_running = false;
                                term.current_command_reported = false;
                                term.refresh_foreground_args(true);
                                check_rename = true;
                                if was_running {
                                    status_changed = true;
                                    let is_agent = term.agent_prompt.active_agent().is_some();
                                    let is_tui = term.last_command.as_deref().is_some_and(
                                        crate::terminal_name::is_interactive_tui_command,
                                    );
                                    let meets_min = elapsed.is_some_and(|d| {
                                        d >= Duration::from_secs(DAEMON_TERM_NOTIFY_MIN_SECS)
                                    });
                                    if !term.exited
                                        && !is_agent
                                        && !is_tui
                                        && meets_min
                                        && !term.wire_notified_since_input
                                    {
                                        term.wire_notified_since_input = true;
                                        let cmd_label = term
                                            .last_command
                                            .clone()
                                            .unwrap_or_else(|| doc.name.clone());
                                        let status = match exit_code {
                                            Some(0) => "✓".to_string(),
                                            Some(c) => format!("✗ exit {c}"),
                                            None => "finished".to_string(),
                                        };
                                        let dur_part = elapsed
                                            .map(|d| format!(" ({}s)", d.as_secs()))
                                            .unwrap_or_default();
                                        notif_msg = Some(ServerMsg::TermNotification {
                                            buf_id,
                                            title: doc.name.clone(),
                                            body: format!("{cmd_label} — {status}{dur_part}"),
                                            exit_code,
                                            bell: false,
                                            command_running: false,
                                            kind: Some(WireTermNotificationKind::CommandFinished),
                                            notif_id: None,
                                            duration_ms: elapsed.map(|d| d.as_millis() as u64),
                                            urgency: None,
                                        });
                                    }
                                }
                            }
                            rustty::PromptMark::PromptStart => {
                                let was_running = term.command_running;
                                term.command_running = false;
                                term.command_started_at = None;
                                term.current_command_reported = false;
                                term.refresh_foreground_args(true);
                                check_rename = true;
                                if was_running {
                                    status_changed = true;
                                }
                            }
                            rustty::PromptMark::CommandStart => {}
                        },
                        rustty::TerminalEvent::Bell => {
                            // Only forward actionable AI-agent bells (when the
                            // agent is not managing its own OSC 99 banners);
                            // skip plain shell bells (backspace, tab-complete, vim Esc).
                            if term.exited
                                || term.agent_prompt.active_agent().is_none()
                                || term.agent_uses_osc99
                                || term.wire_notified_since_input
                            {
                                return;
                            }
                            term.wire_notified_since_input = true;
                            let title = if term.title.is_empty() {
                                doc.name.clone()
                            } else {
                                term.title.clone()
                            };
                            let running = term.command_running;
                            drop(core);
                            hub_bg.broadcast_term_notification(ServerMsg::TermNotification {
                                buf_id,
                                title,
                                body: String::new(),
                                exit_code: None,
                                bell: true,
                                command_running: running,
                                kind: Some(WireTermNotificationKind::Bell),
                                notif_id: None,
                                duration_ms: None,
                                urgency: None,
                            });
                            return;
                        }
                        rustty::TerminalEvent::Notification(notif) => {
                            if term.agent_prompt.active_agent().is_some() {
                                term.agent_uses_osc99 = true;
                            }
                            if notif.urgency == rustty::NotificationUrgency::Low {
                                return;
                            }
                            let is_critical =
                                notif.urgency == rustty::NotificationUrgency::Critical;
                            if term.wire_notified_since_input && !is_critical {
                                return;
                            }
                            term.wire_notified_since_input = true;
                            let title = if notif.title.is_empty() {
                                doc.name.clone()
                            } else {
                                notif.title
                            };
                            let running = term.command_running;
                            let notif_id = (!notif.id.is_empty()).then_some(notif.id);
                            let urgency = Some(notif.urgency as u8);
                            drop(core);
                            hub_bg.broadcast_term_notification(ServerMsg::TermNotification {
                                buf_id,
                                title,
                                body: notif.body,
                                exit_code: None,
                                bell: false,
                                command_running: running,
                                kind: Some(WireTermNotificationKind::Desktop),
                                notif_id,
                                duration_ms: None,
                                urgency,
                            });
                            return;
                        }
                        rustty::TerminalEvent::ClipboardWrite { selection, text } => {
                            if text.len() <= 4 * 1024 * 1024 {
                                drop(core);
                                hub_bg.broadcast_to_subscribers(
                                    buf_id,
                                    ServerMsg::TermClipboard {
                                        buf_id,
                                        selection,
                                        text,
                                    },
                                );
                            }
                            return;
                        }
                        rustty::TerminalEvent::ProcessExited { .. } => {
                            term.exited = true;
                            term.command_running = false;
                            term.command_started_at = None;
                            status_changed = true;
                        }
                        rustty::TerminalEvent::DidUpdate { .. } => {
                            term.refresh_foreground_args(false);
                            check_rename = true;
                        }
                        _ => return,
                    }
                    if status_changed || notif_msg.is_some() {
                        status_summary = Some(SessionCore::summary_of(doc));
                    }
                    let term = doc.terminal.as_mut().unwrap();
                    let snap = snapshot_headless_terminal(term, &mut new_blobs);
                    let dirty_rows = diff_term_rows(term.last_rows.as_deref(), &snap.lines);
                    let prompt_marks = (snap.prompt_marks != term.last_prompt_marks)
                        .then(|| snap.prompt_marks.clone());
                    let images = (snap.images != term.last_images).then(|| snap.images.clone());
                    term.last_rows = Some(snap.lines);
                    term.last_prompt_marks = snap.prompt_marks;
                    term.last_images = snap.images;
                    let rev = doc.rev_log.push(0, vec![], vec![]);
                    ServerMsg::TermOutput {
                        buf_id,
                        rev,
                        title: Some(term.title.clone()),
                        exited: term.exited,
                        delta: WireTermDelta {
                            cols: snap.cols,
                            rows: snap.rows,
                            cursor_col: snap.cursor_col,
                            cursor_row: snap.cursor_row,
                            cursor_visible: snap.cursor_visible,
                            cursor_shape: snap.cursor_shape,
                            dirty_rows,
                            modes: snap.modes,
                            cwd: snap.cwd,
                            scrollback_count: snap.scrollback_count,
                            prompt_marks,
                            images,
                        },
                    }
                };
                if !new_blobs.is_empty() {
                    if core.blobs.len() + new_blobs.len() > 64 {
                        core.blobs.clear();
                    }
                    core.blobs.extend(new_blobs);
                }
                let renamed_summary = if check_rename {
                    maybe_rename_terminal_locked(&mut core, buf_id)
                } else {
                    None
                };
                (msg, renamed_summary, status_summary, notif_msg)
            };
            hub_bg.broadcast_to_subscribers(buf_id, broadcast);
            if let Some(summary) = renamed_summary.or(status_summary) {
                hub_bg.broadcast_all(ServerMsg::BufferUpdated { summary });
            }
            if let Some(notif) = notif_msg {
                hub_bg.broadcast_term_notification(notif);
            }
        });

        let auto_rename = name.trim().is_empty();
        let launch_cwd = cwd.clone();
        let cmd = command.unwrap_or_else(|| {
            let mut env = HashMap::new();
            env.insert("TERM".into(), "xterm-256color".into());
            env.insert("COLORTERM".into(), "truecolor".into());
            rustty::ShellCommand::default_shell(true, Some(PathBuf::from(&cwd)), env, true)
        });
        let launched_executable = cmd.executable.clone();
        let is_shell_launch = crate::terminal_name::is_shell_executable(&launched_executable);
        let launched_args = if is_shell_launch {
            Vec::new()
        } else {
            cmd.arguments.clone()
        };
        session
            .start(&cmd, 8, 16)
            .map_err(|e| format!("spawn terminal: {e}"))?;

        let foreground_args = session.foreground_process_args();
        let mut headless_term = HeadlessTerminal {
            session,
            _observation: obs,
            auto_rename,
            launched_executable,
            launched_args,
            is_shell_launch,
            foreground_args,
            last_command: None,
            last_command_from_shell: false,
            command_running: false,
            command_started_at: None,
            current_command_reported: false,
            agent_prompt: crate::terminal_name::AgentPromptTracker::default(),
            agent_uses_osc99: false,
            wire_notified_since_input: false,
            last_fg_poll: Some(std::time::Instant::now()),
            title: String::new(),
            cwd: Some(launch_cwd),
            exited: false,
            last_rows: None,
            last_prompt_marks: Vec::new(),
            last_images: Vec::new(),
            resize_tracker: TerminalResizeTracker::default(),
        };
        headless_term.record_foreground_command();
        headless_term.sync_active_agent();

        let summary = {
            let mut core = core_arc.lock().unwrap();
            let resolved_name = if auto_rename {
                let desired = headless_term.desired_name();
                crate::terminal_name::unique_terminal_name(&desired, None, |cand| {
                    core.docs.values().any(|d| d.name == cand)
                })
            } else {
                name
            };
            let doc = HeadlessDoc {
                id: buf_id,
                name: resolved_name,
                path: None,
                kind: BufferKind::Terminal,
                buffer: Buffer::new(""),
                hex_bytes: None,
                grid: None,
                terminal: Some(headless_term),
                major_mode: "term-mode".into(),
                modified: false,
                read_only: false,
                rev_log: RevisionLog::new(0),
                highlighter: None,
            };
            let summary = SessionCore::summary_of(&doc);
            core.docs.insert(buf_id, doc);
            summary
        };
        hub.broadcast_all(ServerMsg::BufferAdded { summary });
        Ok(buf_id)
    }

    pub fn open_file(&mut self, path: &Path) -> Result<BufferId, String> {
        let abs = resolve_canonical_path(&self.cwd, path);
        if let Some(existing) = self.docs.values().find(|d| d.path.as_deref() == Some(&abs)) {
            return Ok(existing.id);
        }
        let bytes = read_daemon_file_checked(&abs)?;
        Ok(self.insert_loaded_file(abs, bytes))
    }

    pub fn insert_loaded_file(&mut self, abs: PathBuf, bytes: Vec<u8>) -> BufferId {
        if let Some(existing) = self.docs.values().find(|d| d.path.as_deref() == Some(&abs)) {
            return existing.id;
        }
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.to_string_lossy().to_string());
        // Check spreadsheet extensions BEFORE the binary NUL check (`.xlsx` is a ZIP archive).
        if let Some(ext) = is_grid_extension(&abs) {
            let parsed = if ext == "xlsx" {
                HeadlessGrid::from_xlsx(&bytes).ok()
            } else {
                Some(HeadlessGrid::from_csv(&bytes, ext))
            };
            if let Some(grid) = parsed {
                let read_only = !grid.lossy_reasons.is_empty();
                let id = self.next_id;
                self.next_id += 1;
                self.docs.insert(
                    id,
                    HeadlessDoc {
                        id,
                        name,
                        path: Some(abs),
                        kind: BufferKind::Grid,
                        buffer: Buffer::new(""),
                        hex_bytes: None,
                        grid: Some(Box::new(grid)),
                        terminal: None,
                        major_mode: "grid-mode".into(),
                        modified: false,
                        read_only,
                        rev_log: RevisionLog::new(0),
                        highlighter: None,
                    },
                );
                return id;
            }
        }
        let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
        if is_binary {
            let id = self.next_id;
            self.next_id += 1;
            self.docs.insert(
                id,
                HeadlessDoc {
                    id,
                    name,
                    path: Some(abs),
                    kind: BufferKind::Hex,
                    buffer: Buffer::new(""),
                    hex_bytes: Some(bytes),
                    grid: None,
                    terminal: None,
                    major_mode: "hex-mode".into(),
                    modified: false,
                    read_only: false,
                    rev_log: RevisionLog::new(0),
                    highlighter: None,
                },
            );
            id
        } else {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let mode = guess_mode(&abs);
            self.add_text_buffer(name, Some(abs), text, mode)
        }
    }

    fn is_allowed(&self, doc: &HeadlessDoc) -> bool {
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        !is_excluded_buffer(&doc.name, path_str.as_deref(), &self.exclude_patterns)
    }

    fn summary_of(doc: &HeadlessDoc) -> BufferSummary {
        let size_hint = if let Some(bytes) = &doc.hex_bytes {
            bytes.len()
        } else if let Some(grid) = &doc.grid {
            grid.sheets
                .get(grid.active_sheet)
                .map_or(0, |s| s.wb.used_rows(0))
        } else if let Some(term) = &doc.terminal {
            term.session.total_lines()
        } else {
            doc.buffer.len()
        };
        let command_running = doc.terminal.as_ref().is_some_and(|t| t.command_running);
        BufferSummary {
            buf_id: doc.id,
            name: doc.name.clone(),
            kind: doc.kind,
            path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            major_mode: doc.major_mode.clone(),
            modified: doc.modified,
            read_only: doc.read_only,
            rev: doc.rev_log.current_rev(),
            special_mode: None,
            size_hint,
            command_running,
            has_unread: false,
        }
    }
}

fn guess_mode(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust-mode",
        "scm" => "scheme-mode",
        "py" => "python-mode",
        "js" | "mjs" | "cjs" => "javascript-mode",
        "ts" | "tsx" => "typescript-mode",
        "go" => "go-mode",
        "md" => "markdown-mode",
        "json" => "json-mode",
        "toml" => "toml-mode",
        "yaml" | "yml" => "yaml-mode",
        _ => "fundamental",
    }
}

/// Collect content-addressed image blobs referenced by Markdown image blocks
/// in a headless daemon Writer (`prose-mode`) buffer.
fn collect_daemon_prose_images(
    text: &str,
    doc_path: Option<&Path>,
    blobs: &mut HashMap<String, Vec<u8>>,
) -> HashMap<String, String> {
    use sha2::Digest as _;
    let mut prose_images = HashMap::new();
    let parsed = crate::prose::parse::parse_markdown(text);
    for block in parsed.blocks {
        let crate::prose::parse::ProseBlock::Image { src, .. } = block else {
            continue;
        };
        if prose_images.contains_key(&src) {
            continue;
        }
        let Some(resolved) = crate::prose::image::resolve_image_path(doc_path, &src) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&resolved) else {
            continue;
        };
        if !meta.is_file() || meta.len() > crate::multiplexer::protocol::MAX_UPLOAD_BYTES as u64 {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&resolved) {
            let sha = crate::util::hex_encode(sha2::Sha256::digest(&bytes));
            if blobs.len() >= 64 && !blobs.contains_key(&sha) {
                blobs.clear();
            }
            blobs.entry(sha.clone()).or_insert(bytes);
            prose_images.insert(src, sha);
        }
    }
    prose_images
}

/// [`MultiplexerBackend`] backed directly by a thread-safe headless [`SessionCore`].
pub struct HeadlessMultiplexerBackend {
    pub core: Arc<Mutex<SessionCore>>,
    pub hub: Arc<MultiplexerHub>,
}

impl HeadlessMultiplexerBackend {
    fn save_daemon_buffer(&self, buf_id: BufferId, new_path: Option<&str>) -> Vec<ServerMsg> {
        let (path, data, saved_rev, relocated_snapshot) = {
            let mut core = self.core.lock().unwrap();
            let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            }
            if let Some(raw_target) = new_path {
                let trimmed = raw_target.trim();
                if trimmed.is_empty() {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "save path cannot be empty".into(),
                        client_op_id: None,
                    }];
                }
                let mut target = PathBuf::from(crate::util::expand_tilde(trimmed));
                let cur_name = core.docs[&buf_id].name.clone();
                if trimmed.ends_with('/') || target.is_dir() {
                    target.push(&cur_name);
                }
                let base = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| cur_name.clone());
                let path_str = target.to_string_lossy();
                if is_excluded_buffer(&base, Some(&path_str), &core.exclude_patterns) {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: format!("path '{}' is excluded by host policy", target.display()),
                        client_op_id: None,
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                doc.path = Some(target);
                doc.name = base;
            }
            let Some(path) = core.docs[&buf_id].path.clone() else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: "buffer has no visited file path".into(),
                    client_op_id: None,
                }];
            };

            let is_prose = matches!(
                core.docs[&buf_id].major_mode.as_str(),
                "prose-mode" | "prose" | "writer-mode" | "writer"
            );
            let mut relocated_any = false;
            if is_prose {
                let staged_root = core
                    .uploads_dir_override
                    .clone()
                    .unwrap_or_else(|| super::multiplexer_cache_dir().join("uploads"));
                let text = core.docs[&buf_id].buffer.full_text();
                let (updated, relocated) = crate::prose::image::relocate_staged_images_in_markdown(
                    &text,
                    &staged_root,
                    &path,
                    crate::prose::image::DEFAULT_PROSE_IMAGE_DIR,
                );
                if !relocated.is_empty() {
                    relocated_any = true;
                    let doc = core.docs.get_mut(&buf_id).unwrap();
                    let len = doc.buffer.len();
                    doc.buffer.replace(0..len, &updated);
                    doc.rev_log.push_full_replace(HOST_CLIENT_ID);
                    for r in &relocated {
                        if let Ok(bytes) = std::fs::read(&r.dest_path) {
                            core.blobs.entry(r.sha256.clone()).or_insert(bytes);
                        }
                    }
                }
            }

            let doc = &core.docs[&buf_id];
            let data = if let Some(grid) = doc.grid.as_deref() {
                match grid.to_save_bytes() {
                    Ok(b) => b,
                    Err(e) => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: e,
                            client_op_id: None,
                        }];
                    }
                }
            } else if let Some(hex) = &doc.hex_bytes {
                hex.clone()
            } else {
                doc.buffer.full_text().into_bytes()
            };
            let saved_rev = doc.rev_log.current_rev();
            let snapshot = if relocated_any || new_path.is_some() {
                let text = doc.buffer.full_text();
                let name = doc.name.clone();
                let path_s = doc.path.as_ref().map(|p| p.to_string_lossy().into_owned());
                let major_mode = doc.major_mode.clone();
                let read_only = doc.read_only;
                let prose_images = if is_prose {
                    collect_daemon_prose_images(&text, Some(&path), &mut core.blobs)
                } else {
                    HashMap::new()
                };
                Some(ServerMsg::TextSnapshot {
                    buf_id,
                    rev: saved_rev,
                    text,
                    meta: Box::new(TextMeta {
                        name,
                        path: path_s,
                        major_mode,
                        minor_modes: vec![],
                        modified: false,
                        read_only,
                        special_mode: None,
                        narrow: None,
                        locals: HashMap::new(),
                    }),
                    decorations: Box::new(DecorationState {
                        prose_images,
                        ..Default::default()
                    }),
                })
            } else {
                None
            };
            (path, data, saved_rev, snapshot)
        };
        if let Err(e) = write_file_atomic(&path, &data) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: format!("save {}: {e}", path.display()),
                client_op_id: None,
            }];
        }
        let summary = {
            let mut core = self.core.lock().unwrap();
            let Some(doc) = core.docs.get_mut(&buf_id) else {
                return vec![];
            };
            if doc.rev_log.current_rev() == saved_rev {
                doc.modified = false;
            }
            SessionCore::summary_of(doc)
        };
        if let Some(snap) = relocated_snapshot {
            self.hub.broadcast_to_subscribers(buf_id, snap);
        }
        self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        vec![]
    }
}

impl MultiplexerBackend for HeadlessMultiplexerBackend {
    fn session_id(&self) -> String {
        self.core.lock().unwrap().session_id.clone()
    }

    fn host_name(&self) -> String {
        self.core.lock().unwrap().host_name.clone()
    }

    fn cwd(&self) -> String {
        self.core.lock().unwrap().cwd.clone()
    }

    fn capabilities(&self) -> Vec<String> {
        vec![
            "text".into(),
            "terminal".into(),
            "term_paste".into(),
            "term_rich".into(),
            "term_scrollback".into(),
            "spawn_terminal".into(),
            "uploads".into(),
            "prose_images".into(),
            "grid".into(),
            "hex".into(),
            "deflate".into(),
        ]
    }

    fn list_buffers(&self) -> Vec<BufferSummary> {
        let core = self.core.lock().unwrap();
        let mut out: Vec<BufferSummary> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(SessionCore::summary_of)
            .collect();
        out.sort_by_key(|b| b.buf_id);
        out
    }

    fn subscribe(
        &self,
        client_id: ClientId,
        buf_id: BufferId,
        last_seen_rev: Option<u64>,
        viewport: Option<ViewportHint>,
    ) -> Result<Vec<ServerMsg>, (ErrorCode, String)> {
        let want_highlights = self.hub.client_allows_syntax_highlights(client_id);
        let mut core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(since) = last_seen_rev
            && doc.kind == BufferKind::Text
            && let Some(catchup) = doc.rev_log.deltas_since(since)
        {
            let latest_rev = catchup
                .last()
                .map(|d| d.rev)
                .unwrap_or_else(|| doc.rev_log.current_rev());
            let had_deltas = !catchup.is_empty();
            let mut out: Vec<ServerMsg> = catchup
                .into_iter()
                .map(|op| ServerMsg::TextDelta {
                    buf_id,
                    rev: op.rev,
                    origin_client: op.origin_client,
                    ack_client_op: None,
                    edits: op.edits.clone(),
                })
                .collect();
            if want_highlights && had_deltas {
                let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                out.push(build_daemon_syntax_highlights(doc, latest_rev, 0, end));
            }
            return Ok(out);
        }
        match doc.kind {
            BufferKind::Hex => {
                let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                let (offset, len) = match viewport {
                    Some(ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    }) => (byte_offset.min(bytes.len()), byte_len.min(256 * 1024)),
                    _ => (0, 64 * 1024),
                };
                let end = (offset + len).min(bytes.len());
                Ok(vec![ServerMsg::HexSnapshot {
                    buf_id,
                    rev: doc.rev_log.current_rev(),
                    byte_len: bytes.len(),
                    page_offset: offset,
                    bytes_b64: B64.encode(&bytes[offset..end]),
                }])
            }
            BufferKind::Terminal => {
                let mut new_blobs = HashMap::new();
                let (rev, snapshot) = {
                    let Some(term) = doc.terminal.as_ref() else {
                        return Err((ErrorCode::Internal, "missing terminal backend".into()));
                    };
                    (
                        doc.rev_log.current_rev(),
                        snapshot_headless_terminal(term, &mut new_blobs),
                    )
                };
                if !new_blobs.is_empty() {
                    if core.blobs.len() + new_blobs.len() > 64 {
                        core.blobs.clear();
                    }
                    core.blobs.extend(new_blobs);
                }
                Ok(vec![ServerMsg::TermSnapshot {
                    buf_id,
                    rev,
                    snapshot,
                }])
            }
            BufferKind::Grid => {
                let Some(grid) = doc.grid.as_deref() else {
                    return Err((ErrorCode::Internal, "missing grid backend".into()));
                };
                let (sheet, r0, r1, c0, c1) = match viewport {
                    Some(ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    }) => (sheet, row_start, row_end, col_start, col_end),
                    _ => (grid.active_sheet, 0, 200, 0, 40),
                };
                Ok(vec![ServerMsg::GridSnapshot {
                    buf_id,
                    rev: doc.rev_log.current_rev(),
                    meta: grid.meta(doc.modified, doc.read_only),
                    window: grid.viewport_data(sheet, r0, r1, c0, c1),
                }])
            }
            _ => {
                let text = doc.buffer.full_text();
                let doc_path = doc.path.clone();
                let is_prose = matches!(
                    doc.major_mode.as_str(),
                    "prose-mode" | "prose" | "writer-mode" | "writer"
                );
                let prose_images = if is_prose {
                    collect_daemon_prose_images(&text, doc_path.as_deref(), &mut core.blobs)
                } else {
                    HashMap::new()
                };
                let doc = core.docs.get(&buf_id).unwrap();
                let rev = doc.rev_log.current_rev();
                let mut out = vec![ServerMsg::TextSnapshot {
                    buf_id,
                    rev,
                    text,
                    meta: Box::new(TextMeta {
                        name: doc.name.clone(),
                        path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                        major_mode: doc.major_mode.clone(),
                        minor_modes: vec![],
                        modified: doc.modified,
                        read_only: doc.read_only,
                        special_mode: None,
                        narrow: None,
                        locals: HashMap::new(),
                    }),
                    decorations: Box::new(DecorationState {
                        prose_images,
                        ..Default::default()
                    }),
                }];
                if want_highlights {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    out.push(build_daemon_syntax_highlights(doc, rev, 0, end));
                }
                Ok(out)
            }
        }
    }

    fn read_buffer_bytes(
        &self,
        buf_id: BufferId,
        offset: usize,
        len: usize,
    ) -> Result<(Vec<u8>, usize), (ErrorCode, String)> {
        let core = self.core.lock().unwrap();
        let doc = core.docs.get(&buf_id).ok_or((
            ErrorCode::BufferNotFound,
            format!("buffer {buf_id} not found"),
        ))?;
        if !core.is_allowed(doc) {
            return Err((ErrorCode::Forbidden, "buffer is private".into()));
        }
        if let Some(bytes) = &doc.hex_bytes {
            let start = offset.min(bytes.len());
            let end = (start + len.min(1024 * 1024)).min(bytes.len());
            Ok((bytes[start..end].to_vec(), bytes.len()))
        } else {
            let text = doc.buffer.full_text();
            let raw = text.as_bytes();
            let start = offset.min(raw.len());
            let end = (start + len.min(1024 * 1024)).min(raw.len());
            Ok((raw[start..end].to_vec(), raw.len()))
        }
    }

    fn read_blob(&self, sha256: &str) -> Option<Vec<u8>> {
        self.core.lock().unwrap().blobs.get(sha256).cloned()
    }

    fn upload_buffer_image(
        &self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        if bytes.len() > crate::multiplexer::protocol::MAX_UPLOAD_BYTES {
            return Err((
                ErrorCode::PayloadTooLarge,
                format!(
                    "upload exceeds {} byte limit",
                    crate::multiplexer::protocol::MAX_UPLOAD_BYTES
                ),
            ));
        }
        if !crate::prose::image::is_supported_image_path(Path::new(filename)) {
            return Err((
                ErrorCode::InvalidRequest,
                format!("unsupported image format: {filename}"),
            ));
        }
        let doc_path = {
            let core = self.core.lock().unwrap();
            let doc = core.docs.get(&buf_id).ok_or((
                ErrorCode::BufferNotFound,
                format!("buffer {buf_id} not found"),
            ))?;
            if !core.is_allowed(doc) {
                return Err((ErrorCode::Forbidden, "buffer is private".into()));
            }
            if doc.read_only {
                return Err((
                    ErrorCode::ReadOnlyOrNarrowed,
                    format!("buffer {} is read-only", doc.name),
                ));
            }
            doc.path.clone()
        };
        let resp = if let Some(path) = doc_path {
            let placed = crate::prose::image::place_image_beside_doc(
                &path,
                crate::prose::image::DEFAULT_PROSE_IMAGE_DIR,
                filename,
                bytes,
            )
            .map_err(|e| (ErrorCode::Internal, e))?;
            UploadResponse {
                path: placed.abs_path.to_string_lossy().into_owned(),
                size: bytes.len(),
                sha256: placed.sha256,
                markdown_src: Some(placed.markdown_src),
                staged: false,
            }
        } else {
            let uploads_dir = self
                .core
                .lock()
                .unwrap()
                .uploads_dir_override
                .clone()
                .unwrap_or_else(|| super::multiplexer_cache_dir().join("uploads"));
            super::server::stage_upload_in_dir(&uploads_dir, filename, bytes)?
        };
        let mut core = self.core.lock().unwrap();
        if core.blobs.len() >= 64 {
            core.blobs.clear();
        }
        core.blobs
            .entry(resp.sha256.clone())
            .or_insert_with(|| bytes.to_vec());
        Ok(resp)
    }

    fn handle_client_msg(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        msg: ClientMsg,
    ) -> Vec<ServerMsg> {
        match msg {
            ClientMsg::TextEdit {
                buf_id,
                base_rev,
                client_op_id,
                edits,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a text buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(rebased) = doc.rev_log.rebase_edits(base_rev, &edits, client_id) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ResyncRequired,
                        message: "revision outside history window".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &rebased);
                if let Some((_, hl)) = doc.highlighter.as_mut() {
                    hl.set_text(doc.buffer.rope());
                }
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, applied.clone(), inverse);
                let hl_msg = self.hub.has_syntax_highlight_subscribers(buf_id).then(|| {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    build_daemon_syntax_highlights(doc, rev, 0, end)
                });
                let is_prose = matches!(
                    doc.major_mode.as_str(),
                    "prose-mode" | "prose" | "writer-mode" | "writer"
                );
                let maybe_img_edit = is_prose
                    && applied
                        .iter()
                        .any(|e| e.text.contains("![") || e.text.contains(')'));
                let prose_dec = if maybe_img_edit {
                    let text = doc.buffer.full_text();
                    let doc_path = doc.path.clone();
                    let prose_images =
                        collect_daemon_prose_images(&text, doc_path.as_deref(), &mut core.blobs);
                    Some(DecorationState {
                        prose_images,
                        ..Default::default()
                    })
                } else {
                    None
                };
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::TextDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        edits: applied.clone(),
                    },
                );
                if let Some(dec) = prose_dec.clone() {
                    self.hub.broadcast_to_subscribers_except(
                        buf_id,
                        Some(client_id),
                        ServerMsg::DecorationsDelta {
                            buf_id,
                            rev,
                            decorations: Box::new(dec),
                        },
                    );
                }
                if let Some(hl) = hl_msg.clone() {
                    self.hub
                        .broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
                }
                let mut reply = vec![ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    edits: applied,
                }];
                if let Some(dec) = prose_dec {
                    reply.push(ServerMsg::DecorationsDelta {
                        buf_id,
                        rev,
                        decorations: Box::new(dec),
                    });
                }
                if let Some(hl) = hl_msg
                    && self.hub.client_allows_syntax_highlights(client_id)
                {
                    reply.push(hl);
                }
                reply
            }
            ClientMsg::TextUndo { buf_id, redo } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Text || doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: if redo {
                            "buffer cannot be redone".into()
                        } else {
                            "buffer cannot be undone".into()
                        },
                        client_op_id: None,
                    }];
                }
                let prepared = if redo {
                    doc.rev_log.prepare_selective_redo(client_id)
                } else {
                    doc.rev_log.prepare_selective_undo(client_id)
                };
                let Some(edits) = prepared else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: if redo {
                            "no recent undo to redo".into()
                        } else {
                            "no recent edit to undo".into()
                        },
                        client_op_id: None,
                    }];
                };
                let (applied, inverse) = apply_edits_to_buffer(&mut doc.buffer, &edits);
                if let Some((_, hl)) = doc.highlighter.as_mut() {
                    hl.set_text(doc.buffer.rope());
                }
                doc.modified = true;
                let rev = if redo {
                    doc.rev_log.push_redo(client_id, applied.clone(), inverse)
                } else {
                    doc.rev_log.push_undo(client_id, applied.clone(), inverse)
                };
                let hl_msg = self.hub.has_syntax_highlight_subscribers(buf_id).then(|| {
                    let end = doc.buffer.len().min(AUTO_HIGHLIGHT_MAX_BYTES);
                    build_daemon_syntax_highlights(doc, rev, 0, end)
                });
                drop(core);

                let delta = ServerMsg::TextDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: None,
                    edits: applied,
                };
                self.hub
                    .broadcast_to_subscribers_except(buf_id, Some(client_id), delta.clone());
                if let Some(hl) = hl_msg.clone() {
                    self.hub
                        .broadcast_syntax_highlights_except(buf_id, Some(client_id), hl);
                }
                let mut reply = vec![delta];
                if let Some(hl) = hl_msg
                    && self.hub.client_allows_syntax_highlights(client_id)
                {
                    reply.push(hl);
                }
                reply
            }
            ClientMsg::UpdateViewport { buf_id, viewport } => {
                let core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                if let (
                    BufferKind::Hex,
                    ViewportHint::Hex {
                        byte_offset,
                        byte_len,
                    },
                ) = (doc.kind, &viewport)
                {
                    let bytes = doc.hex_bytes.as_deref().unwrap_or(&[]);
                    let start = (*byte_offset).min(bytes.len());
                    let end = (start + (*byte_len).min(256 * 1024)).min(bytes.len());
                    return vec![ServerMsg::HexSnapshot {
                        buf_id,
                        rev: doc.rev_log.current_rev(),
                        byte_len: bytes.len(),
                        page_offset: start,
                        bytes_b64: B64.encode(&bytes[start..end]),
                    }];
                }
                if let (
                    BufferKind::Grid,
                    ViewportHint::Grid {
                        sheet,
                        row_start,
                        row_end,
                        col_start,
                        col_end,
                    },
                ) = (doc.kind, viewport)
                    && let Some(grid) = doc.grid.as_deref()
                {
                    return vec![ServerMsg::GridSnapshot {
                        buf_id,
                        rev: doc.rev_log.current_rev(),
                        meta: grid.meta(doc.modified, doc.read_only),
                        window: grid.viewport_data(sheet, row_start, row_end, col_start, col_end),
                    }];
                }
                vec![]
            }
            ClientMsg::TermResize { buf_id, cols, rows } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let resize_op = {
                    let mut core = self.core.lock().unwrap();
                    let policy = core.resize_policy;
                    let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                    if !allowed {
                        return vec![];
                    }
                    core.docs
                        .get_mut(&buf_id)
                        .and_then(|d| d.terminal.as_mut())
                        .and_then(|term| {
                            term.resize_tracker
                                .on_remote_resize(policy, client_id, cols, rows)
                                .map(|(c, r)| (term.session.clone(), c as usize, r as usize))
                        })
                };
                // Resize outside `self.core` lock: `TerminalSession::resize` broadcasts
                // `DidUpdate` synchronously to our observer, which locks `self.core`.
                if let Some((session, target_c, target_r)) = resize_op {
                    session.resize(target_c, target_r, target_c * 8, target_r * 16);
                }
                vec![]
            }
            ClientMsg::TermPaste { buf_id, text } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                if !text.is_empty() {
                    let (session, resize_op) = {
                        let mut core = self.core.lock().unwrap();
                        let policy = core.resize_policy;
                        let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                        if allowed {
                            match core
                                .docs
                                .get_mut(&buf_id)
                                .and_then(|d| d.terminal.as_mut())
                            {
                                Some(t) => {
                                    t.record_paste_text(&text);
                                    let resize = t
                                        .resize_tracker
                                        .on_remote_interaction(policy, client_id)
                                        .map(|(c, r)| (t.session.clone(), c as usize, r as usize));
                                    (Some(t.session.clone()), resize)
                                }
                                None => (None, None),
                            }
                        } else {
                            (None, None)
                        }
                    };
                    if let Some((rsess, c, r)) = resize_op {
                        rsess.resize(c, r, c * 8, r * 16);
                    }
                    if let Some(session) = session {
                        session.send_paste(&text);
                    }
                }
                vec![]
            }
            ClientMsg::TermMouse {
                buf_id,
                button,
                kind,
                col,
                row,
                modifiers,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                if let Some((btn, ev, mods)) = wire_mouse_to_rustty(button, kind, modifiers) {
                    let (session, resize_op) = {
                        let mut core = self.core.lock().unwrap();
                        let policy = core.resize_policy;
                        let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                        if allowed {
                            match core
                                .docs
                                .get_mut(&buf_id)
                                .and_then(|d| d.terminal.as_mut())
                            {
                                Some(t) => {
                                    let resize = (ev == rustty::MouseEventKind::Press)
                                        .then(|| {
                                            t.resize_tracker
                                                .on_remote_interaction(policy, client_id)
                                                .map(|(c, r)| {
                                                    (t.session.clone(), c as usize, r as usize)
                                                })
                                        })
                                        .flatten();
                                    (Some(t.session.clone()), resize)
                                }
                                None => (None, None),
                            }
                        } else {
                            (None, None)
                        }
                    };
                    if let Some((rsess, c, r)) = resize_op {
                        rsess.resize(c, r, c * 8, r * 16);
                    }
                    if let Some(session) = session {
                        session.send_mouse(btn, ev, col, row, mods);
                    }
                }
                vec![]
            }
            ClientMsg::TermFocus { buf_id, focused } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let (session, resize_op) = {
                    let mut core = self.core.lock().unwrap();
                    let policy = core.resize_policy;
                    let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                    if allowed {
                        match core
                            .docs
                            .get_mut(&buf_id)
                            .and_then(|d| d.terminal.as_mut())
                        {
                            Some(t) => {
                                let resize = focused
                                    .then(|| {
                                        t.resize_tracker
                                            .on_remote_interaction(policy, client_id)
                                            .map(|(c, r)| {
                                                (t.session.clone(), c as usize, r as usize)
                                            })
                                    })
                                    .flatten();
                                (Some(t.session.clone()), resize)
                            }
                            None => (None, None),
                        }
                    } else {
                        (None, None)
                    }
                };
                if let Some((rsess, c, r)) = resize_op {
                    rsess.resize(c, r, c * 8, r * 16);
                }
                if let Some(session) = session {
                    session.send_focus(focused);
                }
                vec![]
            }
            ClientMsg::TermScroll {
                buf_id,
                req_id,
                display_offset,
            } => {
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let snap = session.snapshot_at_offset(display_offset);
                let (lines, prompt_marks) = snapshot_rows_and_marks(&snap);
                vec![ServerMsg::TermScrollbackPage {
                    buf_id,
                    req_id,
                    display_offset: snap.display_offset,
                    scrollback_count: snap.scrollback_count,
                    lines,
                    prompt_marks,
                }]
            }
            ClientMsg::TermSearch {
                buf_id,
                req_id,
                query,
                case_sensitive,
            } => {
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let scrollback_count =
                    session.with_terminal(|t, _| t.active_screen().scrollback.len());
                let matches = if query.is_empty() {
                    Vec::new()
                } else {
                    session
                        .search_matches(&query, case_sensitive)
                        .into_iter()
                        .take(5000)
                        .map(|m| WireTermSearchMatch {
                            line: m.line,
                            start_col: m.start_col,
                            length: m.length,
                        })
                        .collect()
                };
                vec![ServerMsg::TermSearchResults {
                    buf_id,
                    req_id,
                    scrollback_count,
                    matches,
                }]
            }
            ClientMsg::TermPromptNav {
                buf_id,
                req_id,
                direction,
                current_display_offset,
            } => {
                let session = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| t.session.clone())
                };
                let Some(session) = session else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("terminal buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let (display_offset, output, message) = crate::terminal::prompt_nav_for_session(
                    &session,
                    direction,
                    current_display_offset,
                );
                vec![ServerMsg::TermPromptNavResult {
                    buf_id,
                    req_id,
                    display_offset,
                    output,
                    message,
                }]
            }
            ClientMsg::TermResolveLink {
                buf_id,
                req_id,
                row,
                col,
                display_offset,
            } => {
                let info = {
                    let core = self.core.lock().unwrap();
                    core.docs
                        .get(&buf_id)
                        .filter(|d| core.is_allowed(d))
                        .and_then(|d| d.terminal.as_ref())
                        .map(|t| (t.session.clone(), t.cwd.clone(), core.cwd.clone()))
                };
                let Some((session, term_cwd, fallback_cwd)) = info else {
                    return vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: col,
                        end_col: col,
                        target: None,
                    }];
                };
                let cwd_path = term_cwd.as_deref().map(Path::new);
                let fallback = Path::new(&fallback_cwd);
                match crate::terminal::resolve_link_for_session(
                    &session,
                    cwd_path,
                    row,
                    col,
                    display_offset,
                    fallback,
                ) {
                    Some((target, start_col, end_col)) => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col,
                        end_col,
                        target: Some(wire_link_from_term_target(target)),
                    }],
                    None => vec![ServerMsg::TermLinkResolved {
                        buf_id,
                        req_id,
                        row,
                        start_col: col,
                        end_col: col,
                        target: None,
                    }],
                }
            }
            ClientMsg::SpawnTerminal { name, directory } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let (term_name, target_dir) = {
                    let core = self.core.lock().unwrap();
                    let chosen_name = name
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_default();
                    let dir = directory
                        .filter(|d| !d.trim().is_empty())
                        .map(|d| resolve_canonical_path(&core.cwd, Path::new(&d)))
                        .filter(|p| p.is_dir())
                        .unwrap_or_else(|| PathBuf::from(&core.cwd));
                    (chosen_name, dir)
                };
                let mut env = HashMap::new();
                env.insert("TERM".into(), "xterm-256color".into());
                env.insert("COLORTERM".into(), "truecolor".into());
                let cmd = rustty::ShellCommand::default_shell(true, Some(target_dir), env, true);
                match SessionCore::spawn_terminal(
                    &self.core,
                    &self.hub,
                    term_name,
                    Some(cmd),
                    80,
                    24,
                ) {
                    Ok(_) => vec![],
                    Err(e) => vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: e,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::GridOp {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(grid) = doc.grid.as_deref_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a grid buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                let sheet_count = grid.sheets.len();
                let mut changed_coords: Vec<(usize, usize)> = Vec::new();
                let mut invalidate_viewport = false;
                let mut meta_changed = false;
                let sheet_idx: usize;

                match op {
                    GridMutation::SetCell {
                        sheet,
                        row,
                        col,
                        input,
                    } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        let stored = if input.starts_with('=') && input.len() > 1 {
                            sheets::formula::engine::store_formula(&input)
                        } else {
                            input
                        };
                        grid.sheets[sheet].wb.set_cell(0, row, col, &stored);
                        changed_coords.push((row, col));
                    }
                    GridMutation::ClearRange {
                        sheet,
                        row_start,
                        col_start,
                        row_end,
                        col_end,
                    } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        let mut batch = Vec::new();
                        for r in row_start..row_end.min(row_start.saturating_add(10_000)) {
                            for c in col_start..col_end.min(col_start.saturating_add(256)) {
                                batch.push((r, c, String::new()));
                                changed_coords.push((r, c));
                            }
                        }
                        grid.sheets[sheet].wb.set_cells(0, &batch);
                    }
                    GridMutation::InsertRows { sheet, at, count } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        grid.sheets[sheet].wb.insert_rows(0, at, count.min(1000));
                        invalidate_viewport = true;
                        meta_changed = true;
                    }
                    GridMutation::DeleteRows { sheet, at, count } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        grid.sheets[sheet].wb.delete_rows(0, at, count.min(1000));
                        invalidate_viewport = true;
                        meta_changed = true;
                    }
                    GridMutation::InsertCols { sheet, at, count } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        grid.sheets[sheet].wb.insert_cols(0, at, count.min(256));
                        invalidate_viewport = true;
                        meta_changed = true;
                    }
                    GridMutation::DeleteCols { sheet, at, count } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        grid.sheets[sheet].wb.delete_cols(0, at, count.min(256));
                        invalidate_viewport = true;
                        meta_changed = true;
                    }
                    GridMutation::SortCol {
                        sheet,
                        col,
                        ascending,
                    } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        let header = grid.sheets[sheet].wb.header(0);
                        grid.sheets[sheet]
                            .wb
                            .sort_by_column(0, col, ascending, header);
                        invalidate_viewport = true;
                    }
                    GridMutation::SetCellStyle {
                        sheet,
                        row,
                        col,
                        style,
                    } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        let mut fmt = grid.sheets[sheet].formats.get(row, col);
                        fmt.bold = style.bold;
                        fmt.wrap = style.wrap;
                        fmt.num = style
                            .num_fmt
                            .as_deref()
                            .and_then(sheets::grid::cellfmt::NumCode::intern);
                        grid.sheets[sheet].formats.set(row, col, fmt);
                        changed_coords.push((row, col));
                    }
                    GridMutation::RenameSheet { sheet, name } if sheet < sheet_count => {
                        sheet_idx = sheet;
                        grid.sheets[sheet].wb.rename_sheet(0, &name);
                        meta_changed = true;
                    }
                    GridMutation::AddSheet { name } => {
                        grid.sheets.push(HeadlessGridSheet {
                            wb: sheets::Workbook::from_cells(&name, Vec::new()),
                            formulas: sheets::FormulaEngine::new(),
                            formats: sheets::CellFormats::default(),
                        });
                        sheet_idx = grid.sheets.len() - 1;
                        meta_changed = true;
                        invalidate_viewport = true;
                    }
                    GridMutation::DeleteSheet { sheet }
                        if sheet < sheet_count && sheet_count > 1 =>
                    {
                        grid.sheets.remove(sheet);
                        if grid.active_sheet >= grid.sheets.len() {
                            grid.active_sheet = grid.sheets.len() - 1;
                        }
                        sheet_idx = grid.active_sheet;
                        meta_changed = true;
                        invalidate_viewport = true;
                    }
                    _ => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: "sheet index out of range or unsupported grid op".into(),
                            client_op_id: Some(client_op_id),
                        }];
                    }
                }

                grid.recalc_sheet(sheet_idx, &changed_coords, invalidate_viewport);
                let mut report_coords = changed_coords;
                if !invalidate_viewport {
                    for pos in grid.sheets[sheet_idx].formulas.positions() {
                        if !report_coords.contains(&pos) {
                            report_coords.push(pos);
                        }
                    }
                }
                let updated_cells: Vec<WireGridCell> = if invalidate_viewport {
                    Vec::new()
                } else {
                    report_coords
                        .into_iter()
                        .map(|(r, c)| grid.wire_cell(sheet_idx, r, c))
                        .collect()
                };
                doc.modified = true;
                let meta = meta_changed.then(|| grid.meta(doc.modified, doc.read_only));
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                let delta = GridAppliedDelta {
                    sheet: sheet_idx,
                    cells: updated_cells,
                    meta,
                    invalidate_viewport,
                };
                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::GridDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        delta: delta.clone(),
                    },
                );
                vec![ServerMsg::GridDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    delta,
                }]
            }
            ClientMsg::HexEdit {
                buf_id,
                base_rev: _,
                client_op_id,
                op,
            } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let decoded = match op.decode_checked(MAX_EDIT_BYTES) {
                    Ok(d) => d,
                    Err((code, message)) => {
                        return vec![ServerMsg::Error {
                            code,
                            message,
                            client_op_id: Some(client_op_id),
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let doc = core.docs.get_mut(&buf_id).unwrap();
                if doc.kind != BufferKind::Hex {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                if doc.read_only {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::ReadOnlyOrNarrowed,
                        message: "buffer is read-only".into(),
                        client_op_id: Some(client_op_id),
                    }];
                }
                let Some(bytes) = doc.hex_bytes.as_mut() else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "buffer is not a hex buffer".into(),
                        client_op_id: Some(client_op_id),
                    }];
                };
                decoded.apply_to_vec(bytes);
                let new_len = bytes.len();
                doc.modified = true;
                let rev = doc.rev_log.push(client_id, vec![], vec![]);
                drop(core);

                self.hub.broadcast_to_subscribers_except(
                    buf_id,
                    Some(client_id),
                    ServerMsg::HexDelta {
                        buf_id,
                        rev,
                        origin_client: client_id,
                        ack_client_op: None,
                        op: op.clone(),
                        new_len,
                    },
                );
                vec![ServerMsg::HexDelta {
                    buf_id,
                    rev,
                    origin_client: client_id,
                    ack_client_op: Some(client_op_id),
                    op,
                    new_len,
                }]
            }
            ClientMsg::OpenFile { path } => {
                if !perms.can_open_files {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "cannot open files".into(),
                        client_op_id: None,
                    }];
                }
                let (cwd, exclude_patterns) = {
                    let core = self.core.lock().unwrap();
                    (core.cwd.clone(), core.exclude_patterns.clone())
                };
                let abs = resolve_canonical_path(&cwd, Path::new(&path));
                let abs_str = abs.to_string_lossy();
                let basename = abs
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| abs_str.to_string());
                if is_excluded_buffer(&basename, Some(&abs_str), &exclude_patterns)
                    || is_excluded_buffer(&basename, Some(&path), &exclude_patterns)
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: format!("path '{path}' matches sensitive exclusion pattern"),
                        client_op_id: None,
                    }];
                }
                // Check if already open before doing disk I/O.
                if let Some(existing) = self
                    .core
                    .lock()
                    .unwrap()
                    .docs
                    .values()
                    .find(|d| d.path.as_deref() == Some(abs.as_path()))
                    .map(SessionCore::summary_of)
                {
                    return vec![ServerMsg::BufferAdded { summary: existing }];
                }
                let bytes = match read_daemon_file_checked(&abs) {
                    Ok(b) => b,
                    Err(e) => {
                        return vec![ServerMsg::Error {
                            code: ErrorCode::InvalidRequest,
                            message: e,
                            client_op_id: None,
                        }];
                    }
                };
                let mut core = self.core.lock().unwrap();
                let id = core.insert_loaded_file(abs, bytes);
                let summary = SessionCore::summary_of(&core.docs[&id]);
                drop(core);
                self.hub.broadcast_all(ServerMsg::BufferAdded { summary });
                vec![]
            }
            ClientMsg::SaveBuffer { buf_id } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                self.save_daemon_buffer(buf_id, None)
            }
            ClientMsg::SaveBufferAs { buf_id, path } => {
                if !perms.can_save {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                self.save_daemon_buffer(buf_id, Some(&path))
            }
            ClientMsg::KillBuffer { buf_id } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                if core.docs.remove(&buf_id).is_some() {
                    drop(core);
                    self.hub.broadcast_all(ServerMsg::BufferRemoved { buf_id });
                }
                vec![]
            }
            ClientMsg::RenameBuffer { buf_id, name } => {
                if !perms.can_edit {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Forbidden,
                        message: "read-only access".into(),
                        client_op_id: None,
                    }];
                }
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: "empty buffer name".into(),
                        client_op_id: None,
                    }];
                }
                let mut core = self.core.lock().unwrap();
                let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
                if !allowed {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                }
                if core
                    .docs
                    .iter()
                    .any(|(&id, d)| id != buf_id && d.name == trimmed)
                {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message: format!("buffer name `{trimmed}' is in use"),
                        client_op_id: None,
                    }];
                }
                let summary = if let Some(doc) = core.docs.get_mut(&buf_id) {
                    doc.name = trimmed.to_string();
                    if let Some(term) = doc.terminal.as_mut() {
                        term.auto_rename = false;
                    }
                    Some(SessionCore::summary_of(doc))
                } else {
                    None
                };
                drop(core);
                if let Some(summary) = summary {
                    self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
                }
                vec![]
            }
            ClientMsg::ListDirectory { req_id, path } => {
                let (cwd, exclude) = {
                    let core = self.core.lock().unwrap();
                    (core.cwd.clone(), core.exclude_patterns.clone())
                };
                let dir_path = path
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(cwd));
                match crate::multiplexer::list_directory_entries(&dir_path, &exclude) {
                    Ok((resolved_path, entries)) => vec![ServerMsg::DirectoryListing {
                        req_id,
                        path: resolved_path,
                        entries,
                    }],
                    Err(message) => vec![ServerMsg::Error {
                        code: ErrorCode::InvalidRequest,
                        message,
                        client_op_id: None,
                    }],
                }
            }
            ClientMsg::ListCommands { req_id, .. } => vec![ServerMsg::CommandList {
                req_id,
                commands: Vec::new(),
            }],
            ClientMsg::RequestHighlights {
                buf_id,
                start_byte,
                end_byte,
            } => {
                let core = self.core.lock().unwrap();
                let Some(doc) = core.docs.get(&buf_id).filter(|d| core.is_allowed(d)) else {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::BufferNotFound,
                        message: format!("buffer {buf_id} not found"),
                        client_op_id: None,
                    }];
                };
                let rev = doc.rev_log.current_rev();
                let capped_end = end_byte.min(start_byte.saturating_add(MAX_REQUEST_HIGHLIGHT_BYTES));
                vec![build_daemon_syntax_highlights(
                    doc, rev, start_byte, capped_end,
                )]
            }
            ClientMsg::OpenMagit { .. } => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message:
                    "remote magit requires a GUI Macros host (not supported by headless --serve daemon)"
                        .into(),
                client_op_id: None,
            }],
            _ => vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "operation not supported by headless multiplexer daemon".into(),
                client_op_id: None,
            }],
        }
    }

    fn handle_term_input(
        &self,
        client_id: ClientId,
        perms: &PeerPermissions,
        buf_id: BufferId,
        bytes: &[u8],
    ) {
        if !perms.can_edit || bytes.is_empty() {
            return;
        }
        let (session, resize_op, renamed_summary) = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            let allowed = core.docs.get(&buf_id).is_some_and(|d| core.is_allowed(d));
            if allowed {
                let (session, resize, changed) =
                    match core.docs.get_mut(&buf_id).and_then(|d| d.terminal.as_mut()) {
                        Some(t) => {
                            let changed = t.record_input_bytes(bytes);
                            let resize = t
                                .resize_tracker
                                .on_remote_interaction(policy, client_id)
                                .map(|(c, r)| (t.session.clone(), c as usize, r as usize));
                            (Some(t.session.clone()), resize, changed)
                        }
                        None => (None, None, false),
                    };
                let renamed = if changed {
                    maybe_rename_terminal_locked(&mut core, buf_id)
                } else {
                    None
                };
                (session, resize, renamed)
            } else {
                (None, None, None)
            }
        };
        if let Some((rsess, c, r)) = resize_op {
            rsess.resize(c, r, c * 8, r * 16);
        }
        if let Some(session) = session {
            session.send_bytes(bytes.to_vec());
        }
        if let Some(summary) = renamed_summary {
            self.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
    }

    fn on_client_unsubscribed(&self, client_id: ClientId, buf_id: BufferId) {
        let resize_op = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            core.docs
                .get_mut(&buf_id)
                .and_then(|d| d.terminal.as_mut())
                .and_then(|term| {
                    term.resize_tracker
                        .on_remote_leave(policy, client_id)
                        .map(|(c, r)| (term.session.clone(), c as usize, r as usize))
                })
        };
        if let Some((session, c, r)) = resize_op {
            session.resize(c, r, c * 8, r * 16);
        }
    }

    fn on_client_suspended(&self, client_id: ClientId) {
        self.on_client_disconnected(client_id);
    }

    fn on_client_disconnected(&self, client_id: ClientId) {
        let pending_resizes: Vec<(Arc<rustty::TerminalSession>, usize, usize)> = {
            let mut core = self.core.lock().unwrap();
            let policy = core.resize_policy;
            let mut resizes = Vec::new();
            for doc in core.docs.values_mut() {
                if let Some(term) = doc.terminal.as_mut()
                    && let Some((c, r)) = term.resize_tracker.on_remote_leave(policy, client_id)
                {
                    resizes.push((term.session.clone(), c as usize, r as usize));
                }
            }
            resizes
        };
        for (session, c, r) in pending_resizes {
            session.resize(c, r, c * 8, r * 16);
        }
    }

    fn log(&self, line: String) {
        eprintln!("[macros-multiplexer] {line}");
    }
}

/// CLI entry point for `macros --serve [OPTIONS] [FILE...]`.
pub fn run_serve(args: &[String]) -> i32 {
    let state_dir = multiplexer_state_dir();
    let cfg = load_config(&state_dir);

    let mut transport_mode = cfg.transport;
    let mut hostname = cfg.hostname.clone();
    let mut port = cfg.local_https_port;
    let mut bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut auth_key: Option<String> = std::env::var("MACROS_TAILSCALE_AUTHKEY")
        .or_else(|_| std::env::var("TS_AUTHKEY"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    let mut token: Option<String> = None;
    let mut ephemeral = cfg.ephemeral;
    let mut spawn_shell = false;
    let mut resize_policy = cfg.resize_policy;
    let mut files: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tailscale" => transport_mode = TransportMode::Tailnet,
            "--local-https" => transport_mode = TransportMode::LocalHttps,
            "--ephemeral" | "--multiplexer-ephemeral" => ephemeral = true,
            "--shell" | "--term" => spawn_shell = true,
            "--resize-policy" => match args.get(i + 1) {
                Some(v) => {
                    resize_policy = TerminalResizePolicy::parse(v);
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --resize-policy");
                    return 2;
                }
            },
            "--name" | "--multiplexer-name" => match args.get(i + 1) {
                Some(v) => {
                    hostname = v.clone();
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for {}", args[i]);
                    return 2;
                }
            },
            "--port" => match args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                Some(v) => {
                    port = v;
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: invalid or missing value for --port");
                    return 2;
                }
            },
            "--bind" => match args.get(i + 1).and_then(|s| s.parse::<IpAddr>().ok()) {
                Some(v) => {
                    bind_addr = v;
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: invalid or missing value for --bind");
                    return 2;
                }
            },
            "--auth-key" => match args.get(i + 1) {
                Some(v) => {
                    auth_key = Some(v.clone());
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --auth-key");
                    return 2;
                }
            },
            "--token" => match args.get(i + 1) {
                Some(v) => {
                    token = Some(v.clone());
                    i += 2;
                    continue;
                }
                None => {
                    eprintln!("macros --serve: missing value for --token");
                    return 2;
                }
            },
            "-h" | "--help" => {
                println!(
                    "Usage: macros --serve [--tailscale | --local-https] [--name <hostname>] \
                     [--port <port>] [--bind <ip>] [--auth-key <tskey>] [--token <token>] \
                     [--shell] [--resize-policy <active|smallest|host>] [--ephemeral] [FILE...]"
                );
                return 0;
            }
            a if !a.starts_with('-') => files.push(PathBuf::from(a)),
            _ => {}
        }
        i += 1;
    }

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    let mut core = SessionCore::new(hostname.clone(), cwd);
    core.resize_policy = resize_policy;
    if !cfg.exclude_patterns.is_empty() {
        core.exclude_patterns = cfg.exclude_patterns.clone();
    }
    for f in &files {
        if let Err(e) = core.open_file(f) {
            eprintln!("macros --serve: warning: {e}");
        }
    }

    let core_arc = Arc::new(Mutex::new(core));
    let hub = Arc::new(MultiplexerHub::new());
    if spawn_shell
        && let Err(e) =
            SessionCore::spawn_terminal(&core_arc, &hub, "*terminal*".into(), None, 80, 24)
    {
        eprintln!("macros --serve: warning: failed to spawn shell terminal: {e}");
    }
    let shared_names: Vec<String> = {
        let core = core_arc.lock().unwrap();
        let mut names: Vec<String> = core
            .docs
            .values()
            .filter(|d| core.is_allowed(d))
            .map(|d| d.name.clone())
            .collect();
        names.sort();
        names
    };
    let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
        core: core_arc,
        hub: hub.clone(),
    });

    let persist_dir = (!ephemeral).then(|| state_dir.clone());
    let paired_tokens = Arc::new(PairedTokenStore::load(persist_dir.clone()));

    let auth_handle: Arc<Mutex<AuthPolicy>>;
    let pairing_slot: Arc<Mutex<Option<Arc<crate::multiplexer::server::PairingStore>>>> =
        Arc::new(Mutex::new(None));
    let transport: Arc<dyn MultiplexerTransport> = match transport_mode {
        TransportMode::LocalHttps => {
            // Empty static token when `--token` isn't passed: paired device tokens in
            // `tokens.json` handle auth cleanly across restarts.
            let tok = token.unwrap_or_default();
            let tr = match LocalHttpsTransport::bind_with_state_dir(
                bind_addr,
                port,
                None,
                persist_dir.as_deref(),
            ) {
                Ok(t) => Arc::new(t),
                Err(e) => {
                    eprintln!("macros --serve: bind failed: {e}");
                    return 1;
                }
            };
            auth_handle = Arc::new(Mutex::new(AuthPolicy::Token {
                token: tok,
                level: AccessLevel::Owner,
            }));
            tr
        }
        TransportMode::Tailnet => {
            let policy = match cfg.auth_policy {
                AuthPolicyKind::Token => {
                    let tok = match token.or_else(|| random_hex(24).ok()) {
                        Some(t) => t,
                        None => {
                            eprintln!("macros --serve: OS CSPRNG failed while generating token");
                            return 1;
                        }
                    };
                    AuthPolicy::Token {
                        token: tok,
                        level: AccessLevel::Owner,
                    }
                }
                AuthPolicyKind::TailnetAllowlist => AuthPolicy::TailnetAllowlist {
                    owner_user_id: None,
                    host_is_tagged: false,
                    entries: cfg
                        .allowlist
                        .iter()
                        .map(|u| (u.clone(), AccessLevel::ReadWrite))
                        .collect(),
                    bearer_token: token,
                },
                AuthPolicyKind::OwnerOnly => AuthPolicy::OwnerOnly {
                    owner_user_id: None,
                    owner_login: None,
                    host_is_tagged: false,
                    bearer_token: token,
                },
            };
            auth_handle = Arc::new(Mutex::new(policy));
            let auth_for_owner = auth_handle.clone();
            let pairing_for_status = pairing_slot.clone();
            let auth_for_status = auth_handle.clone();
            Arc::new(TailnetTransport::start(TailnetConfig {
                hostname: hostname.clone(),
                control_url: cfg.control_url.clone(),
                auth_key,
                ephemeral,
                state_dir,
                open_browser_on_auth: false,
                on_owner: Some(Arc::new(move |uid, login, is_tagged| {
                    let mut guard = auth_for_owner.lock().unwrap();
                    match &mut *guard {
                        AuthPolicy::OwnerOnly {
                            owner_user_id,
                            owner_login,
                            host_is_tagged,
                            ..
                        } => {
                            *owner_user_id = uid;
                            *owner_login = login;
                            *host_is_tagged = is_tagged;
                        }
                        AuthPolicy::TailnetAllowlist {
                            owner_user_id,
                            host_is_tagged,
                            ..
                        } => {
                            *owner_user_id = uid;
                            *host_is_tagged = is_tagged;
                        }
                        AuthPolicy::Token { .. } => {}
                    }
                })),
                on_status: Some(Arc::new(move |st| match st {
                    TransportStatus::NeedsAuth { auth_url } => {
                        println!(
                            "Approve this Macros Tailscale device in your browser:\n  {auth_url}"
                        );
                    }
                    TransportStatus::NeedsHttpsEnabled {
                        admin_dns_url,
                        message,
                    } => {
                        eprintln!("{message}\n  {admin_dns_url}");
                    }
                    TransportStatus::Online { fqdn, base_url, .. } => {
                        println!("Macros headless multiplexer server online at {base_url}");
                        if let Some(store) = pairing_for_status.lock().unwrap().as_ref() {
                            let granted_token = match &*auth_for_status.lock().unwrap() {
                                AuthPolicy::Token { token, .. } => Some(token.clone()),
                                AuthPolicy::OwnerOnly { bearer_token, .. }
                                | AuthPolicy::TailnetAllowlist { bearer_token, .. } => {
                                    bearer_token.clone()
                                }
                            };
                            if let Ok(p) =
                                store.generate(&fqdn, None, granted_token, AccessLevel::Owner)
                            {
                                println!("Pairing URI: {}", p.uri);
                                println!("Pair Code:   {} (valid 5 min, single-use)", p.code);
                            }
                        }
                    }
                    TransportStatus::Error { message } => {
                        eprintln!("macros --serve: Tailscale error: {message}");
                    }
                    _ => {}
                })),
                ..Default::default()
            }))
        }
    };

    let server = MultiplexerServer::start_with_auth_and_tokens(
        transport.clone(),
        auth_handle,
        paired_tokens,
        backend,
        hub,
    );
    *pairing_slot.lock().unwrap() = Some(server.pairing().clone());
    if transport_mode == TransportMode::LocalHttps {
        if let Ok(pairing) = server.create_pairing(AccessLevel::Owner) {
            println!("Host:        {hostname}");
            println!("Buffers:     {}", shared_names.join(", "));
            println!("Endpoint:    https://{}", server.authority());
            println!("Pairing URI: {}", pairing.uri);
            println!("Pair Code:   {} (valid 5 min, single-use)", pairing.code);
            println!(
                "Connect:     macros --attach '{}'  (or M-x multiplexer -> a)",
                pairing.uri
            );
        }
    } else if let TransportStatus::Online { base_url, .. } = transport.status()
        && server.pairing().active().is_none()
        && let Ok(pairing) = server.create_pairing(AccessLevel::Owner)
    {
        println!("Macros headless multiplexer server online at {base_url}");
        println!("Pairing URI: {}", pairing.uri);
        println!("Pair Code:   {} (valid 5 min, single-use)", pairing.code);
    }

    // Block until Ctrl-C / SIGTERM cleanly stops the server.
    install_daemon_signal_handlers();
    while !DAEMON_STOP.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
    }
    server.stop("daemon shutting down");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::client::{fetch_buffer_list, pair_exchange};
    use crate::multiplexer::config::parse_pair_uri;

    #[test]
    fn headless_daemon_serves_text_and_hex_without_gui() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-daemon-test-{}",
            crate::multiplexer::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("hello.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let bin_file = tmp.join("blob.bin");
        std::fs::write(&bin_file, [0x00u8, 0xDE, 0xAD, 0xBE, 0xEF]).unwrap();

        let mut core = SessionCore::new("headless-box".into(), tmp.to_string_lossy().into());
        let txt_id = core.open_file(&file).unwrap();
        let hex_id = core.open_file(&bin_file).unwrap();
        assert_eq!(core.docs[&txt_id].kind, BufferKind::Text);
        assert_eq!(core.docs[&hex_id].kind, BufferKind::Hex);

        let tr =
            Arc::new(LocalHttpsTransport::bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0, None).unwrap());
        let hub = Arc::new(MultiplexerHub::new());
        let backend: Arc<dyn MultiplexerBackend> = Arc::new(HeadlessMultiplexerBackend {
            core: Arc::new(Mutex::new(core)),
            hub: hub.clone(),
        });
        let server = MultiplexerServer::start(
            tr,
            AuthPolicy::Token {
                token: "daemon-secret".into(),
                level: AccessLevel::Owner,
            },
            backend,
            hub,
        );

        let pairing = server.create_pairing(AccessLevel::Owner).unwrap();
        let parsed = parse_pair_uri(&pairing.uri).unwrap();
        let exchanged = pair_exchange(&parsed, "cli-test").unwrap();
        assert!(exchanged.token.as_deref().is_some_and(|t| !t.is_empty()));

        let buffers = fetch_buffer_list(
            &exchanged.base_url,
            exchanged.token.as_deref(),
            exchanged.cert_fingerprint.as_deref(),
        )
        .unwrap();
        assert!(
            buffers
                .iter()
                .any(|b| b.name == "hello.rs" && b.kind == BufferKind::Text)
        );
        assert!(
            buffers
                .iter()
                .any(|b| b.name == "blob.bin" && b.kind == BufferKind::Hex)
        );

        server.stop("test complete");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn headless_daemon_supports_grid_formulas_hex_edit_and_terminals() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-daemon-rich-{}",
            crate::multiplexer::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let txt_file = tmp.join("notes.txt");
        std::fs::write(&txt_file, "hello world\n").unwrap();
        let csv_file = tmp.join("budget.csv");
        std::fs::write(&csv_file, "Item,Amount\nCoffee,5\nTea,7\n").unwrap();
        let bin_file = tmp.join("patch.bin");
        std::fs::write(&bin_file, [0x00u8, 0x01, 0x02]).unwrap();

        let mut core = SessionCore::new("rich-box".into(), tmp.to_string_lossy().into());
        core.resize_policy = TerminalResizePolicy::Smallest;
        let txt_id = core.open_file(&txt_file).unwrap();
        let csv_id = core.open_file(&csv_file).unwrap();
        let hex_id = core.open_file(&bin_file).unwrap();
        assert_eq!(core.docs[&txt_id].kind, BufferKind::Text);
        assert_eq!(core.docs[&csv_id].kind, BufferKind::Grid);
        assert_eq!(core.docs[&hex_id].kind, BufferKind::Hex);

        let core_arc = Arc::new(Mutex::new(core));
        let hub = Arc::new(MultiplexerHub::new());
        let backend = HeadlessMultiplexerBackend {
            core: core_arc.clone(),
            hub: hub.clone(),
        };
        let owner = PeerPermissions::for_level(AccessLevel::Owner);

        // 0. TextEdit works on Text buffers (regression test for wrong BufferKind::Hex check).
        let text_msgs = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TextEdit {
                buf_id: txt_id,
                base_rev: 0,
                client_op_id: 99,
                edits: vec![crate::multiplexer::protocol::ByteEdit::new(0, 5, "HELLO")],
            },
        );
        assert!(matches!(
            text_msgs[0],
            ServerMsg::TextDelta {
                ack_client_op: Some(99),
                ..
            }
        ));
        assert_eq!(
            core_arc.lock().unwrap().docs[&txt_id].buffer.full_text(),
            "HELLO world\n"
        );

        // 1. Grid subscribe + formula SetCell + live recalculation.
        let snap_msgs = backend.subscribe(1, csv_id, None, None).unwrap();
        assert!(matches!(snap_msgs[0], ServerMsg::GridSnapshot { .. }));
        let delta_msgs = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::GridOp {
                buf_id: csv_id,
                base_rev: 0,
                client_op_id: 1,
                op: GridMutation::SetCell {
                    sheet: 0,
                    row: 3,
                    col: 1,
                    input: "=SUM(B2:B3)".into(),
                },
            },
        );
        match &delta_msgs[0] {
            ServerMsg::GridDelta { delta, .. } => {
                let sum_cell = delta
                    .cells
                    .iter()
                    .find(|c| c.row == 3 && c.col == 1)
                    .expect("formula cell returned");
                assert_eq!(sum_cell.display, "12");
                assert_eq!(sum_cell.raw.as_deref(), Some("=SUM(B2:B3)"));
            }
            other => panic!("expected GridDelta, got {other:?}"),
        }

        // 2. HexEdit works (regression test for the prior BufferKind::Text check bug).
        let hex_msgs = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::HexEdit {
                buf_id: hex_id,
                base_rev: 0,
                client_op_id: 2,
                op: crate::multiplexer::protocol::HexMutation::Overwrite {
                    offset: 1,
                    bytes_b64: B64.encode([0xFFu8]),
                },
            },
        );
        assert!(matches!(
            hex_msgs[0],
            ServerMsg::HexDelta { new_len: 3, .. }
        ));
        assert_eq!(
            core_arc.lock().unwrap().docs[&hex_id].hex_bytes.as_deref(),
            Some(&[0x00u8, 0xFF, 0x02][..])
        );

        // 3. Headless rustty terminal spawns, runs a command, and returns TermSnapshot.
        #[cfg(unix)]
        {
            let cmd = rustty::ShellCommand::shell_script(
                "printf 'HEADLESS_TERM_OK\\r\\n'",
                Some("/bin/sh".into()),
                None,
                Default::default(),
            );
            let term_id = SessionCore::spawn_terminal(
                &core_arc,
                &hub,
                "*terminal*".into(),
                Some(cmd),
                80,
                24,
            )
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut saw_text = false;
            while std::time::Instant::now() < deadline {
                let msgs = backend.subscribe(1, term_id, None, None).unwrap();
                if let ServerMsg::TermSnapshot { snapshot, .. } = &msgs[0] {
                    let combined: String = snapshot
                        .lines
                        .iter()
                        .flat_map(|r| r.runs.iter().map(|run| run.text.as_str()))
                        .collect();
                    if combined.contains("HEADLESS_TERM_OK") {
                        saw_text = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(saw_text, "headless terminal did not stream output");

            // TermResize and Smallest-policy disconnect must NOT deadlock `self.core`.
            let _ = backend.handle_client_msg(
                1,
                &owner,
                ClientMsg::TermResize {
                    buf_id: term_id,
                    cols: 100,
                    rows: 30,
                },
            );
            let _ = backend.handle_client_msg(
                2,
                &owner,
                ClientMsg::TermResize {
                    buf_id: term_id,
                    cols: 70,
                    rows: 20,
                },
            );
            backend.on_client_disconnected(2);
            let msgs = backend.subscribe(1, term_id, None, None).unwrap();
            assert!(matches!(
                msgs[0],
                ServerMsg::TermSnapshot {
                    snapshot: WireTermSnapshot {
                        cols: 100,
                        rows: 30,
                        ..
                    },
                    ..
                }
            ));

            // TermPaste enforces read-only permissions and forwards bracketed-paste-aware text.
            let ro = PeerPermissions::for_level(AccessLevel::ReadOnly);
            let ro_paste = backend.handle_client_msg(
                3,
                &ro,
                ClientMsg::TermPaste {
                    buf_id: term_id,
                    text: "/tmp/file.png".into(),
                },
            );
            assert!(matches!(
                ro_paste.as_slice(),
                [ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }]
            ));

            let ok_paste = backend.handle_client_msg(
                1,
                &owner,
                ClientMsg::TermPaste {
                    buf_id: term_id,
                    text: "/tmp/file.png".into(),
                },
            );
            assert!(ok_paste.is_empty());

            // TermScroll & TermSearch work read-only over the headless terminal.
            let scroll_reply = backend.handle_client_msg(
                3,
                &ro,
                ClientMsg::TermScroll {
                    buf_id: term_id,
                    req_id: 11,
                    display_offset: 0,
                },
            );
            assert!(matches!(
                scroll_reply.as_slice(),
                [ServerMsg::TermScrollbackPage { req_id: 11, .. }]
            ));

            let search_reply = backend.handle_client_msg(
                3,
                &ro,
                ClientMsg::TermSearch {
                    buf_id: term_id,
                    req_id: 12,
                    query: "HEADLESS_TERM_OK".into(),
                    case_sensitive: true,
                },
            );
            assert!(matches!(
                search_reply.as_slice(),
                [ServerMsg::TermSearchResults {
                    req_id: 12,
                    matches,
                    ..
                }] if !matches.is_empty()
            ));

            // TermMouse, TermFocus, and SpawnTerminal enforce can_edit.
            assert!(matches!(
                backend
                    .handle_client_msg(
                        3,
                        &ro,
                        ClientMsg::TermMouse {
                            buf_id: term_id,
                            button: 0,
                            kind: 0,
                            col: 1,
                            row: 1,
                            modifiers: 0,
                        },
                    )
                    .as_slice(),
                [ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }]
            ));
            assert!(matches!(
                backend
                    .handle_client_msg(
                        3,
                        &ro,
                        ClientMsg::SpawnTerminal {
                            name: None,
                            directory: None,
                        },
                    )
                    .as_slice(),
                [ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }]
            ));
            assert!(
                backend
                    .handle_client_msg(
                        1,
                        &owner,
                        ClientMsg::TermFocus {
                            buf_id: term_id,
                            focused: true,
                        },
                    )
                    .is_empty()
            );

            // OpenMagit on the headless daemon returns a clear InvalidRequest error.
            assert!(matches!(
                backend
                    .handle_client_msg(
                        1,
                        &owner,
                        ClientMsg::OpenMagit {
                            directory: Some(tmp.to_string_lossy().into_owned()),
                        },
                    )
                    .as_slice(),
                [ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    ..
                }]
            ));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn daemon_writer_upload_buffer_image_and_save_buffer_as() {
        let tmp = std::env::temp_dir().join(format!("macros-daemon-prose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let post = tmp.join("post.md");
        std::fs::write(&post, "# Post\n").unwrap();

        let mut core = SessionCore::new("daemon".into(), tmp.to_string_lossy().into_owned());
        core.uploads_dir_override = Some(tmp.join("uploads"));
        let saved_id = core.insert_loaded_file(post.clone(), b"# Post\n".to_vec());
        core.docs.get_mut(&saved_id).unwrap().major_mode = "prose-mode".into();

        let unsaved_id =
            core.add_text_buffer("untitled.md".into(), None, "# Draft\n".into(), "prose-mode");
        let initial_rev = core.docs[&unsaved_id].rev_log.current_rev();

        let backend = HeadlessMultiplexerBackend {
            core: Arc::new(Mutex::new(core)),
            hub: Arc::new(MultiplexerHub::new()),
        };

        assert!(backend.capabilities().iter().any(|c| c == "prose_images"));

        // 1. Saved prose buffer places image in `<doc_dir>/assets/pic.png`.
        let png_bytes = b"\x89PNG\r\n\x1a\nFAKE-PNG-BYTES";
        let resp = backend
            .upload_buffer_image(saved_id, "pic.png", png_bytes)
            .unwrap();
        assert_eq!(resp.markdown_src.as_deref(), Some("assets/pic.png"));
        assert!(!resp.staged);
        assert!(tmp.join("assets/pic.png").exists());
        assert_eq!(
            backend.read_blob(&resp.sha256).as_deref(),
            Some(&png_bytes[..])
        );

        // Unsupported file extension is rejected.
        assert!(
            backend
                .upload_buffer_image(saved_id, "bad.rs", b"fn x(){}")
                .is_err()
        );

        // 2. Unsaved prose buffer stages image, then SaveBufferAs relocates it beside the new file.
        let staged_resp = backend
            .upload_buffer_image(unsaved_id, "hero.png", png_bytes)
            .unwrap();
        assert!(staged_resp.staged);
        let staged_src = staged_resp.markdown_src.clone().unwrap();

        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        let edit_reply = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TextEdit {
                buf_id: unsaved_id,
                base_rev: initial_rev,
                client_op_id: 1,
                edits: vec![crate::multiplexer::protocol::ByteEdit::new(
                    8,
                    8,
                    format!("\n![Hero](<{staged_src}>)\n"),
                )],
            },
        );
        assert!(
            edit_reply
                .iter()
                .any(|m| matches!(m, ServerMsg::DecorationsDelta { decorations, .. } if decorations.prose_images.contains_key(&staged_src))),
            "expected DecorationsDelta with staged prose image (staged_src={staged_src:?}), got: {edit_reply:?}"
        );

        let dest_dir = tmp.join("published");
        std::fs::create_dir_all(&dest_dir).unwrap();
        let dest_file = dest_dir.join("story.md");
        let save_reply = backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::SaveBufferAs {
                buf_id: unsaved_id,
                path: dest_file.to_string_lossy().into_owned(),
            },
        );
        assert!(
            save_reply.is_empty(),
            "expected clean save-as: {save_reply:?}"
        );

        let saved_text = std::fs::read_to_string(&dest_file).unwrap();
        assert!(
            saved_text.contains("![Hero](assets/hero.png)"),
            "expected relocated relative path, got:\n{saved_text}"
        );
        assert!(dest_dir.join("assets/hero.png").exists());

        // Subscribing now returns prose_images mapped to assets/hero.png.
        let snap = backend.subscribe(2, unsaved_id, None, None).unwrap();
        assert!(
            snap.iter().any(|m| matches!(
                m,
                ServerMsg::TextSnapshot { decorations, .. }
                    if decorations.prose_images.get("assets/hero.png") == Some(&staged_resp.sha256)
            )),
            "expected TextSnapshot with prose_images for assets/hero.png"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn headless_daemon_streams_opt_in_syntax_highlights_only_to_capable_clients() {
        let mut core = SessionCore::new("hl-box".into(), "/tmp".into());
        let rs_id = core.add_text_buffer(
            "main.rs".into(),
            Some(PathBuf::from("/tmp/main.rs")),
            "fn main() {\n    let s = \"hello\";\n}\n".into(),
            "rust-mode",
        );
        let core_arc = Arc::new(Mutex::new(core));
        let hub = Arc::new(MultiplexerHub::new());
        let owner = PeerPermissions::for_level(AccessLevel::Owner);

        let (ios_id, ios_outbox) = hub
            .register_client_with_token(
                "ios".into(),
                "ios".into(),
                owner.clone(),
                None,
                crate::multiplexer::server::ClientCaps {
                    allow_syntax_highlights: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (desktop_id, desktop_outbox) = hub
            .register_client_with_token(
                "desktop".into(),
                "desktop".into(),
                owner.clone(),
                None,
                crate::multiplexer::server::ClientCaps::default(),
            )
            .unwrap();
        hub.set_subscribed(ios_id, rs_id, true);
        hub.set_subscribed(desktop_id, rs_id, true);

        let backend = HeadlessMultiplexerBackend {
            core: core_arc.clone(),
            hub: hub.clone(),
        };

        // 1. Subscribing as iOS returns TextSnapshot + SyntaxHighlights with Rust tokens.
        let ios_sub = backend.subscribe(ios_id, rs_id, None, None).unwrap();
        assert_eq!(ios_sub.len(), 2);
        assert!(matches!(ios_sub[0], ServerMsg::TextSnapshot { .. }));
        match &ios_sub[1] {
            ServerMsg::SyntaxHighlights {
                buf_id,
                rev,
                spans,
                language,
                ..
            } => {
                assert_eq!(*buf_id, rs_id);
                assert_eq!(*rev, 0);
                assert_eq!(language.as_deref(), Some("rust"));
                assert!(spans.iter().any(|s| s.face == "keyword"));
                assert!(spans.iter().any(|s| s.face == "string"));
            }
            other => panic!("expected SyntaxHighlights, got {other:?}"),
        }

        // 2. Subscribing as desktop client returns ONLY TextSnapshot.
        let desktop_sub = backend.subscribe(desktop_id, rs_id, None, None).unwrap();
        assert_eq!(desktop_sub.len(), 1);
        assert!(matches!(desktop_sub[0], ServerMsg::TextSnapshot { .. }));

        // 3. Editing from desktop broadcasts TextDelta + SyntaxHighlights to iOS,
        //    and returns ONLY TextDelta to desktop.
        let edit_reply = backend.handle_client_msg(
            desktop_id,
            &owner,
            ClientMsg::TextEdit {
                buf_id: rs_id,
                base_rev: 0,
                client_op_id: 1,
                edits: vec![crate::multiplexer::protocol::ByteEdit::new(
                    0,
                    0,
                    "// comment\n",
                )],
            },
        );
        assert_eq!(edit_reply.len(), 1);
        assert!(matches!(edit_reply[0], ServerMsg::TextDelta { rev: 1, .. }));

        let (ios_msgs, _, _) = ios_outbox.drain_batch();
        assert_eq!(ios_msgs.len(), 2);
        assert!(matches!(ios_msgs[0], ServerMsg::TextDelta { rev: 1, .. }));
        match &ios_msgs[1] {
            ServerMsg::SyntaxHighlights { rev: 1, spans, .. } => {
                assert!(spans.iter().any(|s| s.face == "comment"));
            }
            other => panic!("expected SyntaxHighlights at rev 1, got {other:?}"),
        }
        let (desktop_msgs, _, _) = desktop_outbox.drain_batch();
        assert!(desktop_msgs.is_empty());

        // 4. On-demand RequestHighlights returns only spans within requested byte range.
        let range_reply = backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::RequestHighlights {
                buf_id: rs_id,
                start_byte: 0,
                end_byte: 11,
            },
        );
        assert_eq!(range_reply.len(), 1);
        match &range_reply[0] {
            ServerMsg::SyntaxHighlights {
                range_start,
                range_end,
                spans,
                ..
            } => {
                assert_eq!((*range_start, *range_end), (0, 11));
                assert!(spans.iter().all(|s| s.end <= 11));
                assert!(spans.iter().any(|s| s.face == "comment"));
            }
            other => panic!("expected SyntaxHighlights for range, got {other:?}"),
        }
    }

    #[test]
    fn headless_daemon_active_terminal_resize_handoff_on_interaction_and_unsubscribe() {
        let mut core = SessionCore::new("term-box".into(), "/tmp".into());
        core.resize_policy = TerminalResizePolicy::Active;
        let core_arc = Arc::new(Mutex::new(core));
        let hub = Arc::new(MultiplexerHub::new());
        let term_id =
            SessionCore::spawn_terminal(&core_arc, &hub, "*term*".into(), None, 80, 24).unwrap();
        let backend = HeadlessMultiplexerBackend {
            core: core_arc.clone(),
            hub: hub.clone(),
        };
        let owner = PeerPermissions::for_level(AccessLevel::Owner);

        let term_dims = || {
            let core = core_arc.lock().unwrap();
            let snap = core.docs[&term_id]
                .terminal
                .as_ref()
                .unwrap()
                .session
                .snapshot();
            (snap.cols, snap.rows)
        };

        // Client 1 sets 100x30, then client 2 (phone) sets 48x22.
        backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 100,
                rows: 30,
            },
        );
        assert_eq!(term_dims(), (100, 30));

        backend.handle_client_msg(
            2,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 48,
                rows: 22,
            },
        );
        assert_eq!(term_dims(), (48, 22));

        // Client 1 gains focus -> PTY hands back to 100x30.
        backend.handle_client_msg(
            1,
            &owner,
            ClientMsg::TermFocus {
                buf_id: term_id,
                focused: true,
            },
        );
        assert_eq!(term_dims(), (100, 30));

        // Client 1 unsubscribes -> PTY hands back to client 2's 48x22.
        backend.on_client_unsubscribed(1, term_id);
        assert_eq!(term_dims(), (48, 22));
    }

    #[test]
    fn headless_daemon_supports_redo_directory_listing_and_suspend_resize_release() {
        let tmp = std::env::temp_dir().join(format!(
            "macros-daemon-mobile-{}",
            crate::multiplexer::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(tmp.join("subdir")).unwrap();
        std::fs::write(tmp.join("alpha.rs"), "fn a() {}\n").unwrap();
        std::fs::write(tmp.join(".env"), "SECRET=123\n").unwrap();
        std::fs::write(tmp.join("id_rsa"), "PRIVATE\n").unwrap();

        let mut core = SessionCore::new("mobile-box".into(), tmp.to_string_lossy().into());
        let rs_id = core.add_text_buffer(
            "alpha.rs".into(),
            Some(tmp.join("alpha.rs")),
            "fn a() {}\n".into(),
            "rust-mode",
        );
        let core_arc = Arc::new(Mutex::new(core));
        let hub = Arc::new(MultiplexerHub::new());
        let term_id =
            SessionCore::spawn_terminal(&core_arc, &hub, "*term*".into(), None, 80, 24).unwrap();
        let owner = PeerPermissions::for_level(AccessLevel::Owner);
        let (ios_id, _) = hub
            .register_client_with_token(
                "ios".into(),
                "ios".into(),
                owner.clone(),
                None,
                crate::multiplexer::server::ClientCaps {
                    allow_syntax_highlights: true,
                    ..Default::default()
                },
            )
            .unwrap();
        hub.set_subscribed(ios_id, rs_id, true);

        let backend = HeadlessMultiplexerBackend {
            core: core_arc.clone(),
            hub: hub.clone(),
        };

        // 1. Edit -> Undo -> Redo round-trip (with updated highlights).
        let _ = backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::TextEdit {
                buf_id: rs_id,
                base_rev: 0,
                client_op_id: 1,
                edits: vec![crate::multiplexer::protocol::ByteEdit::new(0, 0, "// hi\n")],
            },
        );
        assert!(
            core_arc.lock().unwrap().docs[&rs_id]
                .buffer
                .full_text()
                .starts_with("// hi\n")
        );

        let undo_reply = backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::TextUndo {
                buf_id: rs_id,
                redo: false,
            },
        );
        assert!(matches!(undo_reply[0], ServerMsg::TextDelta { .. }));
        assert_eq!(
            core_arc.lock().unwrap().docs[&rs_id].buffer.full_text(),
            "fn a() {}\n"
        );

        let redo_reply = backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::TextUndo {
                buf_id: rs_id,
                redo: true,
            },
        );
        assert!(matches!(redo_reply[0], ServerMsg::TextDelta { .. }));
        assert!(redo_reply.iter().any(|m| matches!(
            m,
            ServerMsg::SyntaxHighlights { spans, .. } if spans.iter().any(|s| s.face == "comment")
        )));
        assert_eq!(
            core_arc.lock().unwrap().docs[&rs_id].buffer.full_text(),
            "// hi\nfn a() {}\n"
        );

        // 2. ListDirectory sorts dirs first and hides sensitive excluded files.
        let dir_reply = backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::ListDirectory {
                req_id: 55,
                path: None,
            },
        );
        match &dir_reply[0] {
            ServerMsg::DirectoryListing {
                req_id: 55,
                entries,
                ..
            } => {
                assert_eq!(
                    entries.len(),
                    2,
                    "expected subdir + alpha.rs only: {entries:?}"
                );
                assert_eq!(entries[0].name, "subdir");
                assert!(entries[0].is_dir);
                assert_eq!(entries[1].name, "alpha.rs");
                assert!(!entries[1].is_dir);
                assert!(entries[1].size > 0);
            }
            other => panic!("expected DirectoryListing, got {other:?}"),
        }

        // 3. Suspending active terminal client hands PTY size back to other client.
        backend.handle_client_msg(
            10,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 100,
                rows: 30,
            },
        );
        backend.handle_client_msg(
            ios_id,
            &owner,
            ClientMsg::TermResize {
                buf_id: term_id,
                cols: 44,
                rows: 20,
            },
        );
        backend.on_client_suspended(ios_id);
        let snap = core_arc.lock().unwrap().docs[&term_id]
            .terminal
            .as_ref()
            .unwrap()
            .session
            .snapshot();
        assert_eq!((snap.cols, snap.rows), (100, 30));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
