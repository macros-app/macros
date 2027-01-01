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
use crate::multiplexer::grid_wire::apply_grid_sheet_mutation;
use crate::multiplexer::ot::{RevisionLog, apply_edits_to_buffer};
use crate::multiplexer::prose_wire::{
    collect_prose_images, insert_blob_bounded, validate_and_place_buffer_image,
};
#[cfg(test)]
use crate::multiplexer::protocol::WireTermSnapshot;
use crate::multiplexer::protocol::{
    BufferSummary, ClientMsg, DecorationState, ErrorCode, GridAppliedDelta, GridMutation,
    ServerMsg, TextMeta, UploadResponse, ViewportHint, WireGridCell, WireTermNotificationKind,
    WireTermSearchMatch,
};
use crate::multiplexer::server::{
    MultiplexerBackend, MultiplexerHub, MultiplexerServer, new_session_id,
};
use crate::multiplexer::term_wire::{
    TermDeltaTracker, TerminalResizeTracker, snapshot_rows_and_marks, wire_link_from_term_target,
    wire_mouse_to_rustty,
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

mod backend;
mod grid;
mod serve;
mod terminal;
#[cfg(test)]
mod tests;

pub use backend::HeadlessMultiplexerBackend;
pub use grid::{HeadlessGrid, HeadlessGridSheet};
pub use serve::run_serve;
pub use terminal::HeadlessTerminal;

use grid::is_grid_extension;
use terminal::snapshot_headless_terminal;

pub(super) static DAEMON_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_daemon_signal(_sig: libc::c_int) {
    DAEMON_STOP.store(true, Ordering::SeqCst);
}

pub(super) fn install_daemon_signal_handlers() {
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
pub(super) const DAEMON_TERM_NOTIFY_MIN_SECS: u64 = 10;

pub(super) fn maybe_rename_terminal_locked(
    core: &mut SessionCore,
    buf_id: BufferId,
) -> Option<BufferSummary> {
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

pub(super) fn build_daemon_highlighter(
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

pub(super) fn build_daemon_syntax_highlights(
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
                    let delta = term.delta_tracker.diff_snapshot(snap);
                    let rev = doc.rev_log.push(0, vec![], vec![]);
                    ServerMsg::TermOutput {
                        buf_id,
                        rev,
                        title: Some(term.title.clone()),
                        exited: term.exited,
                        delta,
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
            delta_tracker: TermDeltaTracker::default(),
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

    pub(super) fn is_allowed(&self, doc: &HeadlessDoc) -> bool {
        let path_str = doc.path.as_ref().map(|p| p.to_string_lossy());
        !is_excluded_buffer(&doc.name, path_str.as_deref(), &self.exclude_patterns)
    }

    pub(super) fn summary_of(doc: &HeadlessDoc) -> BufferSummary {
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
pub(super) fn collect_daemon_prose_images(
    text: &str,
    doc_path: Option<&Path>,
    blobs: &mut HashMap<String, Vec<u8>>,
) -> HashMap<String, String> {
    collect_prose_images(text, doc_path, blobs, 64)
}
