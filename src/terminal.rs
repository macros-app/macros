//! Embedded terminal emulator backend, built on [`rustty`].
//!
//! `rustty` gives us a modern, pure-Rust VT500 / xterm / Ghostty-inspired core —
//! cross-platform PTY management, streaming VT parser, 12-byte packed cell grid,
//! scrollback with soft-wrap reflow, Kitty Keyboard & Graphics protocols, Mode 2026
//! synchronized output, and OSC 7 / 8 / 52 / 133 support — with no renderer of its
//! own. This module owns one [`Terminal`] per running shell: it spawns the PTY via
//! [`rustty::TerminalSession`], forwards redraw / title / child-exit events over a
//! channel to the editor, and builds a plain-data [`TermSnapshot`] for
//! `TerminalElement` in `src/element/terminal.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::UnboundedSender;
use gpui::RenderImage;
pub use rustty::ClipboardPolicy;
pub use rustty::CursorShape as TermCursorShape;
pub use rustty::LineSize as TermLineSize;
pub use rustty::Side;
pub use rustty::UnderlineStyle as TermUnderline;
use rustty::{
    CellFlags, GridPoint, KittyImage, KittyImageFormat, PromptMark, SearchMatch, SelectionMode,
    ShellCommand, StyleFlags, TerminalColor, TerminalConfiguration, TerminalEvent,
    TerminalObservation, TerminalRgb, TerminalSession, TerminalTheme,
};

/// Default number of scrollback lines each terminal keeps.
const DEFAULT_SCROLLING_HISTORY: usize = 10_000;

/// Default `TERM` value when `terminal-term` is unset or blank.
const DEFAULT_TERM: &str = "xterm-256color";

/// Parse a `terminal-clipboard-policy` option string into [`ClipboardPolicy`].
pub fn parse_clipboard_policy(raw: &str) -> ClipboardPolicy {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow" => ClipboardPolicy::Allow,
        "deny" => ClipboardPolicy::Deny,
        _ => ClipboardPolicy::WriteOnly,
    }
}

/// Parse a `terminal-cursor-style` option string into [`TermCursorShape`].
pub fn parse_cursor_shape(raw: &str) -> TermCursorShape {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bar" | "beam" => TermCursorShape::Bar,
        "underline" => TermCursorShape::Underline,
        _ => TermCursorShape::Block,
    }
}

/// Configuration for launching a new [`Terminal`], populated from Scheme options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunchConfig {
    pub scrollback: usize,
    pub shell: String,
    pub login_shell: bool,
    pub term: String,
    pub cursor_shape: TermCursorShape,
    pub bold_is_bright: bool,
    pub shell_integration: bool,
    pub auto_editor: bool,
    pub clipboard_policy: ClipboardPolicy,
    pub tab_group_id: Option<u64>,
}

impl Default for TerminalLaunchConfig {
    fn default() -> Self {
        Self {
            scrollback: DEFAULT_SCROLLING_HISTORY,
            shell: String::new(),
            login_shell: true,
            term: DEFAULT_TERM.to_string(),
            cursor_shape: TermCursorShape::Block,
            bold_is_bright: false,
            shell_integration: true,
            auto_editor: true,
            clipboard_policy: ClipboardPolicy::WriteOnly,
            tab_group_id: None,
        }
    }
}

impl TerminalLaunchConfig {
    pub fn from_settings(settings: &crate::settings::Settings) -> Self {
        Self {
            scrollback: settings.terminal_scrollback(),
            shell: settings.terminal_shell().to_string(),
            login_shell: settings.terminal_login_shell(),
            term: settings.terminal_term().to_string(),
            cursor_shape: parse_cursor_shape(settings.terminal_cursor_style()),
            bold_is_bright: settings.terminal_bold_is_bright(),
            shell_integration: settings.terminal_shell_integration(),
            auto_editor: settings.terminal_auto_editor(),
            clipboard_policy: parse_clipboard_policy(settings.terminal_clipboard_policy()),
            tab_group_id: None,
        }
    }

    fn effective_term(&self) -> &str {
        let trimmed = self.term.trim();
        if trimmed.is_empty() {
            DEFAULT_TERM
        } else {
            trimmed
        }
    }
}

/// Build the [`ShellCommand`] for a terminal launch, honoring explicit `program`
/// invocations, a configured `terminal-shell`, `terminal-login-shell`, and
/// `terminal-shell-integration`.
fn build_shell_command(
    program: Option<(String, Vec<String>)>,
    launch: &TerminalLaunchConfig,
    working_directory: Option<PathBuf>,
    env: HashMap<String, String>,
) -> ShellCommand {
    match program {
        Some((prog, args)) => ShellCommand::command(prog, args, working_directory, env),
        None => {
            let custom_shell = launch.shell.trim();
            if !custom_shell.is_empty() {
                #[cfg(unix)]
                let args = if launch.login_shell {
                    vec!["-l".to_string()]
                } else {
                    Vec::new()
                };
                #[cfg(not(unix))]
                let args = Vec::new();
                let cmd = ShellCommand::command(custom_shell, args, working_directory, env);
                if launch.shell_integration {
                    cmd.with_shell_integration()
                } else {
                    cmd
                }
            } else {
                ShellCommand::default_shell(
                    launch.login_shell,
                    working_directory,
                    env,
                    launch.shell_integration,
                )
            }
        }
    }
}

/// Resolve a cell's foreground [`TerminalColor`], promoting ANSI colors 0..=7 to
/// their bright 8..=15 variants when `bold_is_bright` and bold are both active.
fn resolve_bold_fg_color(
    color: TerminalColor,
    is_bold: bool,
    bold_is_bright: bool,
) -> TerminalColor {
    if bold_is_bright && is_bold {
        match color {
            TerminalColor::Palette(idx @ 0..=7) => TerminalColor::Palette(idx + 8),
            other => other,
        }
    } else {
        color
    }
}

/// Grid dimensions (columns × visible lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub columns: usize,
    pub screen_lines: usize,
}

/// The terminal events the editor reacts to.
#[derive(Debug, Clone)]
pub enum TermEvent {
    /// New grid content — the editor should re-render.
    Wakeup,
    /// The program set the window title (e.g. shell `\e]0;…\a`).
    Title(String),
    /// The shell reported its current working directory via `OSC 7`.
    WorkingDirectory(String),
    /// The shell reported an executed command line (`OSC 633;E` or `OSC 133;C;cmdline=...`).
    Command(String),
    /// Semantic prompt lifecycle mark (`OSC 133;A/B/C/D`).
    Prompt(PromptMark),
    /// Terminal progress indicator state (`OSC 9;4;<state>[;<progress>]`).
    Progress(rustty::ProgressState),
    /// Terminal bell (`BEL` / `0x07`).
    Bell,
    /// The program requested writing `text` to the system clipboard via `OSC 52`.
    ClipboardWrite { selection: String, text: String },
    /// The program queried the system clipboard via `OSC 52;c;?` (only when `Allow`).
    ClipboardQuery { selection: String },
    /// Shell helper invoked a Macros host action via `OSC 51;E;<verb>[;<args>...]`.
    ShellAction { verb: String, args: Vec<String> },
    /// Active project/toolchain environment changed via `OSC 633;P;Env=...`.
    ShellEnv(rustty::ShellEnv),
    /// Desktop notification requested via Kitty `OSC 99`.
    Notification(rustty::DesktopNotification),
    /// Request to close an existing `OSC 99` desktop notification by `id`.
    NotificationClose(String),
    /// The child process exited; the terminal is now dead.
    Exit,
}

/// Summary of a shell command that just finished via `OSC 133;D`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedCommandInfo {
    pub command: Option<String>,
    pub exit_code: Option<i32>,
    pub duration: Option<std::time::Duration>,
}

/// Format the `$EDITOR` / `$VISUAL` / `$GIT_EDITOR` value pointing at `exe --client`.
pub(crate) fn format_macros_client_editor_command(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    if raw
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '&' | ';'))
    {
        let escaped = raw.replace('"', "\\\"");
        format!("\"{escaped}\" --client")
    } else {
        format!("{raw} --client")
    }
}

/// Returns `true` when `host` identifies the local machine (empty, `localhost`,
/// loopback, or matching the OS hostname with/without `.local`).
pub(crate) fn is_local_hostname(host: &str) -> bool {
    let h = host.trim();
    if h.is_empty() || h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1" {
        return true;
    }
    let norm = |s: &str| {
        let low = s.trim().to_ascii_lowercase();
        low.strip_suffix(".local").unwrap_or(&low).to_string()
    };
    let target = norm(h);
    let local = local_hostname();
    !local.is_empty() && target == norm(&local)
}

fn local_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h;
    }
    if let Ok(h) = std::env::var("COMPUTERNAME")
        && !h.trim().is_empty()
    {
        return h;
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `gethostname` writes a NUL-terminated string within `buf.len()`.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    String::new()
}

/// Semantic prompt mark for a visible viewport row (derived from `OSC 133`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermPromptMark {
    /// Active or not-yet-finished prompt (`OSC 133;A`).
    Prompt,
    /// Command launched from this prompt exited with status `0`.
    Success,
    /// Command launched from this prompt exited with a non-zero status.
    Failure(i32),
}

/// Link target resolved from an OSC 8 hyperlink, auto-detected URL, or `file:line[:col]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermLinkTarget {
    Url(String),
    File {
        path: PathBuf,
        line: Option<usize>,
        col: Option<usize>,
    },
}

/// Cache key for decoded terminal images: `(image_id, (src_x, src_y, src_w, src_h))`.
type ImageCacheKey = (u32, (u32, u32, u32, u32));

/// Theme parameters that affect resolved terminal cell colors.
type SnapshotThemeKey = (u32, u32, [u32; 16], bool);

/// Cached per-row resolved terminal cells enabling zero-work snapshot reuse on unchanged frames
/// and O(dirty_rows) incremental updates when only a subset of viewport rows changed.
struct CachedTermSnapshot {
    generation: u64,
    display_offset: usize,
    is_alternate_screen: bool,
    was_sync_frozen: bool,
    cols: usize,
    rows: usize,
    theme_key: SnapshotThemeKey,
    palette: rustty::ColorPalette,
    row_cells: Vec<Vec<TermCell>>,
    row_scaled_texts: Vec<Vec<TermScaledText>>,
    prompt_marks: Vec<Option<TermPromptMark>>,
    row_line_sizes: Vec<TermLineSize>,
    selection: Option<TermSelection>,
    snapshot: TermSnapshot,
}

/// Decoded Kitty / iTerm2 Graphics image ready for GPUI painting, cached by `(id, crop, revision)`.
struct CachedKittyImage {
    revision: u64,
    render_image: Arc<RenderImage>,
    pixel_width: u32,
    pixel_height: u32,
}

/// One visible Kitty / iTerm2 Graphics image placement in viewport grid coordinates.
#[derive(Clone)]
pub struct TermImagePlacement {
    pub image: Arc<RenderImage>,
    /// Viewport row (may be negative if the top of the image scrolled above row 0).
    pub row: i32,
    pub col: usize,
    pub columns: Option<usize>,
    pub rows: Option<usize>,
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Sub-cell pixel offset within the anchor cell (`X=`, `Y=`).
    pub cell_x_offset: u32,
    pub cell_y_offset: u32,
    pub z_index: i32,
}

/// One running terminal: the backing [`TerminalSession`], observer token, and
/// current cell-grid dimensions.
pub struct Terminal {
    pub id: u64,
    /// Name of the editor buffer this terminal is displayed in.
    pub buffer_name: String,
    /// When `true`, the editor automatically updates `buffer_name` as the
    /// active AI agent, shell command, or OSC title changes. Disabled when
    /// created with an explicit name or manually renamed via `rename-buffer`.
    pub auto_rename: bool,
    /// The latest window/shell title, shown in the mode line.
    pub title: String,
    /// Latest working directory reported by `OSC 7` (or initial launch directory).
    pub cwd: Option<PathBuf>,
    /// Non-local hostname reported via `OSC 7` when the shell has SSH'd into a remote machine.
    pub remote_ssh_host: Option<String>,
    /// Remote working directory reported via `OSC 7` while `remote_ssh_host` is active.
    pub remote_ssh_cwd: Option<String>,
    /// Latest active project/toolchain environment reported via `OSC 633;P;Env=...`.
    pub shell_env: rustty::ShellEnv,
    /// Timestamp when the active shell command started (`OSC 133;C`).
    command_started_at: Option<std::time::Instant>,
    /// Elapsed duration of the most recently finished shell command (`OSC 133;D`).
    pub last_command_duration: Option<std::time::Duration>,
    /// Exit code of the most recently finished shell command (`OSC 133;D`).
    pub last_command_exit_code: Option<i32>,
    /// Executable that spawned the PTY (shell or explicit program).
    pub launched_executable: String,
    /// Explicit arguments passed to a direct non-shell launch (`M-x term-run`).
    pub launched_args: Vec<String>,
    /// `true` when this terminal was spawned as an interactive shell.
    pub is_shell_launch: bool,
    /// Cached leading argv tokens of the PTY's foreground process (macOS/Linux).
    pub foreground_args: Vec<String>,
    /// Most recent command executed in the shell (from shell integration or fg poll).
    pub last_command: Option<String>,
    /// `true` when `last_command` came from shell integration (`OSC 633;E` / `133;C`),
    /// preventing child subprocesses (like `rustc` under `cargo`) from clobbering it.
    last_command_from_shell: bool,
    /// `true` between `OSC 133;C` / `633;E` and `OSC 133;D` / `133;A`.
    pub command_running: bool,
    /// `true` when shell integration reported the command line for the
    /// *currently* executing command (e.g. zsh/fish `preexec` `OSC 633;E`), so
    /// child subprocesses don't override it; `false` when `OSC 133;C` fired
    /// without a fresh `633;E` (e.g. bash `PS0`), allowing live foreground
    /// `argv` to show the running command until `PROMPT_COMMAND` reports it.
    current_command_reported: bool,
    /// Tracks the last prompt/command sent interactively to an active AI coding
    /// agent (`agy`, `claude`, `codex`, `cursor`, …).
    agent_prompt: crate::terminal_name::AgentPromptTracker,
    /// Tracks whether an active AI coding agent / chatbot is currently
    /// processing a chat request versus sitting idle at its input prompt.
    agent_activity: crate::terminal_name::AgentActivityTracker,
    /// Last observed `rustty::Terminal::output_generation` while an AI agent is active.
    last_agent_output_gen: u64,
    /// Last observed `rustty::Terminal::visible_text_hash` while an AI agent is active.
    last_agent_text_hash: u64,
    /// Timestamp of the last foreground process poll (throttled on wakeups).
    last_fg_poll: Option<std::time::Instant>,
    /// Last observed value of [`Self::is_running_activity_at`], used to detect
    /// `running: true -> false` completion transitions reliably across both
    /// PTY events and quiet-idle timers.
    last_running_activity: bool,
    /// Timestamp when [`Self::last_running_activity`] most recently transitioned
    /// to `true`, providing a fallback duration for non-`OSC 133` commands.
    running_started_at: Option<std::time::Instant>,
    /// Set once the child process has exited.
    pub exited: bool,
    session: TerminalSession,
    _observation: TerminalObservation,
    size: TermSize,
    /// Active OSC 99 notification focus policies keyed by notification id.
    osc99_focus_on_activate: HashMap<String, bool>,
    /// `true` once the currently active AI agent has emitted a Kitty `OSC 99`
    /// desktop notification, so Macros does not stack a duplicate generic
    /// completion banner on top of the agent's own notifications. Reset when
    /// switching agents or returning to a confirmed interactive shell.
    agent_uses_osc99: bool,
    /// Latch suppressing duplicate multiplexer `TermNotification` bursts from
    /// an oscillating background terminal until the user sends input (local or
    /// remote), pastes, or executes a new shell command.
    wire_notified_since_input: bool,
    image_cache: Mutex<HashMap<ImageCacheKey, CachedKittyImage>>,
    retired_images: Mutex<Vec<Arc<RenderImage>>>,
    snapshot_cache: Mutex<Option<CachedTermSnapshot>>,
}

/// Build the initial environment map injected into every embedded terminal PTY.
fn build_terminal_env(
    id: u64,
    term_name: &str,
    launch: &TerminalLaunchConfig,
    extra_env: &crate::process::EnvOverrides,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("TERM".to_string(), term_name.to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    env.insert("INSIDE_MACROS".to_string(), "1".to_string());
    env.insert("MACROS_TERM_ID".to_string(), id.to_string());
    if let Some(tab_group_id) = launch.tab_group_id {
        env.insert("MACROS_TAB_GROUP_ID".to_string(), tab_group_id.to_string());
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        env.insert("MACROS_BIN".to_string(), exe.to_string_lossy().into_owned());
        if launch.shell_integration && launch.auto_editor {
            #[cfg(windows)]
            let editor_exe = {
                let shim = exe.with_file_name("macros.com");
                if shim.is_file() { shim } else { exe.clone() }
            };
            #[cfg(not(windows))]
            let editor_exe = exe.clone();
            let editor_cmd = format_macros_client_editor_command(&editor_exe);
            env.insert("EDITOR".to_string(), editor_cmd.clone());
            env.insert("VISUAL".to_string(), editor_cmd.clone());
            env.insert("GIT_EDITOR".to_string(), editor_cmd);
        }
    }
    extra_env.apply_to_map(&mut env);
    env
}

impl Terminal {
    /// Spawn a shell in a new PTY and start streaming its output.
    ///
    /// `columns`/`screen_lines` are the initial cell grid; `cell_width`/
    /// `cell_height` are the pixel size of one cell (so programs that query the
    /// pixel viewport get sane numbers). `program` of `None` uses the user's
    /// login shell.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        buffer_name: String,
        columns: usize,
        screen_lines: usize,
        cell_width: u16,
        cell_height: u16,
        program: Option<(String, Vec<String>)>,
        working_directory: Option<PathBuf>,
        extra_env: &crate::process::EnvOverrides,
        launch: TerminalLaunchConfig,
        tx: UnboundedSender<(u64, TermEvent)>,
    ) -> std::io::Result<Self> {
        let columns = columns.max(1);
        let screen_lines = screen_lines.max(1);
        let term_name = launch.effective_term().to_string();

        let env = build_terminal_env(id, &term_name, &launch, extra_env);

        let auto_rename = buffer_name.trim().is_empty();
        let initial_cwd = working_directory.clone();
        let is_shell_launch = match &program {
            None => true,
            Some((prog, _)) => crate::terminal_name::is_shell_executable(prog),
        };
        let launched_args = match &program {
            Some((_, args)) if !is_shell_launch => args.clone(),
            _ => Vec::new(),
        };
        let command = build_shell_command(program, &launch, working_directory, env);
        let launched_executable = command.executable.clone();

        let theme = TerminalTheme {
            bold_is_bright: launch.bold_is_bright,
            ..TerminalTheme::default()
        };

        let config = TerminalConfiguration {
            cols: columns,
            rows: screen_lines,
            max_scrollback: launch.scrollback,
            theme,
            cursor_shape: launch.cursor_shape,
            term: term_name,
            term_program: "Macros".to_string(),
            term_program_version: env!("CARGO_PKG_VERSION").to_string(),
            clipboard_policy: launch.clipboard_policy,
            ..TerminalConfiguration::default()
        };

        let session = TerminalSession::new(config);
        let observation = session.add_observer(move |event| {
            let mapped = match event {
                TerminalEvent::DidUpdate { .. } => TermEvent::Wakeup,
                TerminalEvent::TitleChanged(t) => TermEvent::Title(t),
                TerminalEvent::WorkingDirectoryChanged(dir) => TermEvent::WorkingDirectory(dir),
                TerminalEvent::CommandChanged(cmd) => TermEvent::Command(cmd),
                TerminalEvent::PromptEvent { mark, .. } => TermEvent::Prompt(mark),
                TerminalEvent::ProgressChanged(state) => TermEvent::Progress(state),
                TerminalEvent::Bell => TermEvent::Bell,
                TerminalEvent::ClipboardWrite { selection, text } => {
                    TermEvent::ClipboardWrite { selection, text }
                }
                TerminalEvent::ClipboardQuery { selection } => {
                    TermEvent::ClipboardQuery { selection }
                }
                TerminalEvent::ShellAction { verb, args } => TermEvent::ShellAction { verb, args },
                TerminalEvent::ShellEnvChanged(env) => TermEvent::ShellEnv(env),
                TerminalEvent::Notification(notif) => TermEvent::Notification(notif),
                TerminalEvent::NotificationClosed { id } => TermEvent::NotificationClose(id),
                TerminalEvent::ProcessExited { .. } => TermEvent::Exit,
                _ => return,
            };
            let _ = tx.unbounded_send((id, mapped));
        });

        session
            .start(&command, cell_width.max(1), cell_height.max(1))
            .map_err(std::io::Error::from)?;

        let foreground_args = session.foreground_process_args();

        let mut term = Self {
            id,
            buffer_name,
            auto_rename,
            title: String::new(),
            cwd: initial_cwd,
            remote_ssh_host: None,
            remote_ssh_cwd: None,
            shell_env: rustty::ShellEnv::default(),
            command_started_at: None,
            last_command_duration: None,
            last_command_exit_code: None,
            launched_executable,
            launched_args,
            is_shell_launch,
            foreground_args,
            last_command: None,
            last_command_from_shell: false,
            command_running: false,
            current_command_reported: false,
            agent_prompt: crate::terminal_name::AgentPromptTracker::default(),
            agent_activity: crate::terminal_name::AgentActivityTracker::default(),
            last_agent_output_gen: 0,
            last_agent_text_hash: 0,
            last_fg_poll: Some(std::time::Instant::now()),
            last_running_activity: false,
            running_started_at: None,
            exited: false,
            session,
            _observation: observation,
            size: TermSize {
                columns,
                screen_lines,
            },
            osc99_focus_on_activate: HashMap::new(),
            agent_uses_osc99: false,
            wire_notified_since_input: false,
            image_cache: Mutex::new(HashMap::new()),
            retired_images: Mutex::new(Vec::new()),
            snapshot_cache: Mutex::new(None),
        };
        term.record_foreground_command();
        term.sync_active_agent();
        term.last_running_activity = term.is_running_activity();
        if term.last_running_activity {
            term.running_started_at = Some(std::time::Instant::now());
        }
        Ok(term)
    }

    /// Construct an in-memory terminal with no backing PTY for unit tests.
    #[cfg(test)]
    pub fn new_for_test(
        id: u64,
        buffer_name: String,
        columns: usize,
        screen_lines: usize,
        cwd: Option<PathBuf>,
    ) -> Self {
        let session = TerminalSession::with_size(columns, screen_lines, 100);
        let observation = session.add_observer(|_| {});
        Self {
            id,
            buffer_name,
            auto_rename: false,
            title: String::new(),
            cwd,
            remote_ssh_host: None,
            remote_ssh_cwd: None,
            shell_env: rustty::ShellEnv::default(),
            command_started_at: None,
            last_command_duration: None,
            last_command_exit_code: None,
            launched_executable: "test".to_string(),
            launched_args: Vec::new(),
            is_shell_launch: true,
            foreground_args: Vec::new(),
            last_command: None,
            last_command_from_shell: false,
            command_running: false,
            current_command_reported: false,
            agent_prompt: crate::terminal_name::AgentPromptTracker::default(),
            agent_activity: crate::terminal_name::AgentActivityTracker::default(),
            last_agent_output_gen: 0,
            last_agent_text_hash: 0,
            last_fg_poll: None,
            last_running_activity: false,
            running_started_at: None,
            exited: false,
            session,
            _observation: observation,
            size: TermSize {
                columns,
                screen_lines,
            },
            osc99_focus_on_activate: HashMap::new(),
            agent_uses_osc99: false,
            wire_notified_since_input: false,
            image_cache: Mutex::new(HashMap::new()),
            retired_images: Mutex::new(Vec::new()),
            snapshot_cache: Mutex::new(None),
        }
    }

    /// Feed raw VT/text output directly into the test terminal grid.
    #[cfg(test)]
    pub fn feed_str_for_test(&self, s: &str) {
        self.session.feed_str(s);
    }

    /// Refresh the cached foreground process argv from the PTY, throttled so
    /// high-frequency terminal output never stalls on OS process queries.
    pub fn refresh_foreground_args(&mut self, force: bool) {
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

    /// Record a shell-reported command line (`OSC 633;E` or `OSC 133;C;cmdline`).
    pub fn record_shell_command(&mut self, cmd: String) {
        if !cmd.trim().is_empty() {
            self.last_command = Some(cmd);
            self.last_command_from_shell = true;
            self.command_running = true;
            self.current_command_reported = true;
            self.sync_active_agent();
        }
    }

    /// Update command-running state from an `OSC 133` prompt mark and force a
    /// fresh foreground process check. Returns [`FinishedCommandInfo`] when a
    /// command finishes (`OSC 133;D`).
    pub fn record_prompt_mark(&mut self, mark: PromptMark) -> Option<FinishedCommandInfo> {
        match mark {
            PromptMark::CommandExecuted => {
                self.command_running = true;
                self.command_started_at = Some(std::time::Instant::now());
                self.last_command_duration = None;
                self.last_command_exit_code = None;
                self.refresh_foreground_args(true);
                None
            }
            PromptMark::CommandFinished { exit_code } => {
                self.command_running = false;
                self.current_command_reported = false;
                let duration = self.command_started_at.take().map(|t| t.elapsed());
                self.last_command_duration = duration;
                self.last_command_exit_code = exit_code;
                self.refresh_foreground_args(true);
                Some(FinishedCommandInfo {
                    command: self.last_command.clone(),
                    exit_code,
                    duration,
                })
            }
            PromptMark::PromptStart => {
                // If `CommandExecuted` fired without a matching `CommandFinished`
                // (e.g. an interrupted prompt), clear stale command timing so we
                // never reuse an earlier command's duration.
                if self.command_running {
                    self.command_started_at = None;
                    self.last_command_duration = None;
                    self.last_command_exit_code = None;
                }
                self.command_running = false;
                self.current_command_reported = false;
                self.refresh_foreground_args(true);
                None
            }
            PromptMark::CommandStart => None,
        }
    }

    /// Hostname reported by the most recent `OSC 7` sequence, if any.
    pub fn working_directory_host(&self) -> Option<String> {
        self.session.working_directory_host()
    }

    /// Best-known local working directory for session persistence. Prefers a
    /// fresh local `OSC 7` directory reported by the shell, then the live OS
    /// cwd of the shell process (when running without `OSC 7`), and finally the
    /// tracked `self.cwd` (initial launch directory or last local `OSC 7`
    /// directory — also preserved while SSH'd into a remote host).
    pub fn effective_cwd(&self) -> Option<PathBuf> {
        if self.remote_ssh_host.is_none() {
            if let Some(dir) = self.session.working_directory()
                && self
                    .session
                    .working_directory_host()
                    .as_deref()
                    .is_none_or(is_local_hostname)
            {
                let p = PathBuf::from(&dir);
                if p.is_dir() {
                    return Some(p);
                }
            }
            if let Some(p) = self.session.child_cwd()
                && p.is_dir()
            {
                return Some(p);
            }
        }
        self.cwd.clone()
    }

    /// Horizontal column delta from the shell cursor to `(row, col)` when clicking
    /// inside the active prompt's editable input region (`OSC 133;B`).
    pub fn prompt_input_column_delta(&self, row: usize, col: usize) -> Option<isize> {
        if self.exited || self.command_running {
            return None;
        }
        self.session.prompt_input_column_delta(row, col)
    }

    /// Active project/toolchain environment label (e.g. `"venv:.venv"`).
    pub fn shell_env_label(&self) -> Option<&str> {
        self.shell_env.label.as_deref()
    }

    /// When shell integration hasn't provided command lines for this terminal,
    /// remember any observed non-shell foreground command as `last_command` so
    /// it stays visible even after the command finishes.
    pub fn record_foreground_command(&mut self) {
        if self.last_command_from_shell {
            return;
        }
        if let Some(cmd) = crate::terminal_name::format_foreground_command(&self.foreground_args) {
            self.last_command = Some(cmd);
            self.last_command_from_shell = false;
        }
    }

    fn name_input(&self) -> crate::terminal_name::TerminalNameInput<'_> {
        crate::terminal_name::TerminalNameInput {
            launched_executable: &self.launched_executable,
            launched_args: &self.launched_args,
            is_shell_launch: self.is_shell_launch,
            foreground_args: &self.foreground_args,
            title: &self.title,
            last_command: self.last_command.as_deref(),
            last_agent_command: self.agent_prompt.last_command(),
            command_running: self.command_running && self.current_command_reported,
            cwd: self.cwd.as_deref(),
        }
    }

    pub(crate) fn sync_active_agent(&mut self) {
        let prev = self.agent_prompt.active_agent();
        let agent = crate::terminal_name::detect_active_agent(&self.name_input());
        self.agent_prompt.sync_agent(agent);
        self.agent_activity
            .sync_agent(agent, std::time::Instant::now());
        if agent != prev {
            let returned_to_shell = agent.is_none()
                && crate::terminal_name::is_interactive_shell_args(&self.foreground_args);
            let switched_agent = prev.is_some() && agent.is_some();
            if returned_to_shell || switched_agent {
                self.agent_uses_osc99 = false;
            }
            if agent.is_some() {
                let (out_gen, text_hash) = self.session.output_fingerprint();
                self.last_agent_output_gen = out_gen;
                self.last_agent_text_hash = text_hash;
            }
        }
    }

    /// The AI coding agent currently active in this terminal, if any.
    pub fn active_agent(&self) -> Option<crate::terminal_name::AiAgent> {
        self.agent_prompt.active_agent()
    }

    /// Observe a PTY wakeup event, recording visible-text mutations when an
    /// AI coding agent is active (ignoring local scroll/resize/theme wakeups
    /// and style-only cursor blinks).
    pub fn record_wakeup(&mut self) {
        if self.exited || self.active_agent().is_none() {
            return;
        }
        let (out_gen, text_hash) = self.session.output_fingerprint();
        if out_gen != self.last_agent_output_gen {
            self.last_agent_output_gen = out_gen;
            if text_hash != self.last_agent_text_hash {
                self.last_agent_text_hash = text_hash;
                self.agent_activity.on_output(std::time::Instant::now());
            }
        }
    }

    /// Update the terminal window title (`OSC 0` / `OSC 2`), refresh foreground
    /// process detection, and feed title-spinner/idle signals to agent activity.
    pub fn record_title(&mut self, title: String) {
        self.title = title;
        self.refresh_foreground_args(true);
        if !self.exited && self.active_agent().is_some() {
            self.agent_activity
                .on_title_changed(&self.title, std::time::Instant::now());
        }
    }

    /// Record an `OSC 9;4` terminal progress state change.
    pub fn record_progress(&mut self, state: rustty::ProgressState) {
        if self.exited {
            return;
        }
        if self.active_agent().is_none() {
            self.refresh_foreground_args(true);
        }
        if self.active_agent().is_some() {
            self.agent_activity
                .on_osc_progress(state, std::time::Instant::now());
        }
    }

    /// Record a terminal bell (`BEL` / `0x07`).
    pub fn record_bell(&mut self) {
        if !self.exited && self.active_agent().is_some() {
            self.agent_activity.on_bell(std::time::Instant::now());
        }
    }

    /// Record a local UI interaction forwarded to the PTY (mouse, focus, or
    /// resize) so its immediate repaint is not mistaken for agent processing.
    pub fn record_local_interaction(&mut self) {
        if !self.exited && self.active_agent().is_some() {
            self.agent_activity
                .on_local_interaction(std::time::Instant::now());
        }
    }

    /// Clear tracked agent request activity (called on process exit).
    pub fn clear_agent_activity(&mut self) {
        self.agent_activity.clear();
    }

    /// Whether this terminal should display an active running indicator (such
    /// as the animated three-dot wave in the titlebar tab hover popover).
    ///
    /// For interactive AI coding agents / chatbots whose OS process never exits
    /// until the user quits, this returns `true` only while the agent is
    /// actively processing a chat request. For regular shell and non-agent
    /// terminals, it reflects whether a command or non-shell foreground process
    /// is running.
    pub fn is_running_activity(&self) -> bool {
        self.is_running_activity_at(std::time::Instant::now())
    }

    pub fn is_running_activity_at(&self, now: std::time::Instant) -> bool {
        if self.exited {
            return false;
        }
        if self.active_agent().is_some() {
            return self.agent_activity.is_processing(now);
        }
        self.command_running
            || !self.is_shell_launch
            || crate::terminal_name::format_foreground_command(&self.foreground_args).is_some()
    }

    /// Update the cached running state and return the transition when it
    /// flips (`Some((true, None))` on idle → running, `Some((false, elapsed))`
    /// on running → idle with the elapsed wall time spent running).
    pub fn poll_running_transition_with_elapsed(
        &mut self,
        now: std::time::Instant,
    ) -> Option<(bool, Option<std::time::Duration>)> {
        let now_running = self.is_running_activity_at(now);
        let prev = self.last_running_activity;
        self.last_running_activity = now_running;
        if now_running == prev {
            return None;
        }
        if now_running {
            self.running_started_at = Some(now);
            Some((true, None))
        } else {
            let elapsed = self
                .running_started_at
                .take()
                .map(|started| now.saturating_duration_since(started));
            Some((false, elapsed))
        }
    }

    /// Consume whether the latest AI agent completion transition was backed by
    /// an explicit completion signal rather than a quiet-idle timeout.
    pub fn take_agent_explicit_completion(&mut self) -> bool {
        self.agent_activity.take_explicit_completion()
    }

    /// Whether the currently active AI agent has emitted `OSC 99` desktop
    /// notifications in this session.
    pub fn agent_uses_osc99(&self) -> bool {
        self.agent_uses_osc99
    }

    /// Whether a multiplexer `TermNotification` has already been emitted for
    /// this terminal since the last user input / command start.
    pub fn wire_notified_since_input(&self) -> bool {
        self.wire_notified_since_input
    }

    /// Mark that a multiplexer `TermNotification` was sent for this terminal.
    pub fn mark_wire_notified(&mut self) {
        self.wire_notified_since_input = true;
    }

    /// Reset the multiplexer notification latch (on user input, paste, focus,
    /// or a new shell command starting).
    pub fn reset_wire_notification_latch(&mut self) {
        self.wire_notified_since_input = false;
    }

    /// Remaining duration before an active AI agent's quiet-idle deadline
    /// expires, when the editor should schedule a UI refresh to clear the dots.
    pub fn next_activity_timeout(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.exited || self.active_agent().is_none() {
            return None;
        }
        self.agent_activity.idle_timeout_remaining(now)
    }

    /// Observe raw PTY input bytes to capture the last command/prompt sent to
    /// an active AI coding agent. Returns `true` when the agent's recorded
    /// command changed and the buffer should be auto-renamed.
    pub fn record_input_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        let outcome = self.agent_prompt.record_input_bytes_detailed(bytes);
        self.agent_activity
            .on_user_input(outcome, std::time::Instant::now());
        outcome.command_changed
    }

    /// Observe pasted text so multi-word or multiline pastes sent into an AI
    /// coding agent composer are captured when submitted.
    pub fn record_paste_text(&mut self, text: &str) {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        self.agent_prompt.record_paste(text);
        self.agent_activity.on_user_paste(std::time::Instant::now());
    }

    /// Derive the ideal (un-uniquified) auto-generated buffer name for this
    /// terminal's current state.
    pub fn desired_name(&self) -> String {
        if let Some(host) = self.remote_ssh_host.as_deref() {
            return format!("ssh{}{host}", crate::terminal_name::NAME_SEP);
        }
        crate::terminal_name::format_terminal_name(self.name_input())
    }

    /// Send raw bytes to the PTY (already-encoded key input).
    pub fn input(&self, bytes: Vec<u8>) {
        self.session.send_bytes(bytes);
    }

    /// Encode a [`rustty::KeyEvent`] respecting this terminal's live modes
    /// (`DECCKM` application cursor keys and Kitty Keyboard Protocol flags).
    pub fn encode_key(&self, event: &rustty::KeyEvent) -> Vec<u8> {
        self.session.encode_key(event)
    }

    /// Current terminal input modes (`DECCKM`, mouse tracking, focus events,
    /// bracketed paste) and active Kitty Keyboard Protocol flags.
    pub fn input_modes(&self) -> (rustty::TerminalModes, rustty::KittyKeyboardFlags) {
        self.session.input_modes()
    }

    /// Forward a pointer press/release/move/wheel event to the PTY when mouse
    /// tracking (`9`/`1000`/`1002`/`1003`) is active.
    pub fn send_mouse(
        &self,
        button: rustty::MouseButton,
        kind: rustty::MouseEventKind,
        col: usize,
        row: usize,
        modifiers: rustty::KeyModifiers,
    ) {
        self.session.send_mouse(button, kind, col, row, modifiers);
    }

    /// Forward a pointer event with exact viewport pixel coordinates (for Mode 1016).
    #[allow(clippy::too_many_arguments)]
    pub fn send_mouse_pixels(
        &self,
        button: rustty::MouseButton,
        kind: rustty::MouseEventKind,
        col: usize,
        row: usize,
        pixel_x: usize,
        pixel_y: usize,
        modifiers: rustty::KeyModifiers,
    ) {
        self.session
            .send_mouse_pixels(button, kind, col, row, pixel_x, pixel_y, modifiers);
    }

    /// Translate wheel scrolling into Up/Down arrow keys on the alternate screen
    /// when Mode 1007 (`alternate_scroll`) is enabled. Returns `true` if handled.
    pub fn send_alternate_scroll(&self, lines: i32) -> bool {
        self.session.send_alternate_scroll(lines)
    }

    /// Notify the terminal of dark/light theme changes (`DECSET 2031` / `CSI ? 996 n`).
    pub fn notify_color_scheme(&self, is_dark: bool) {
        self.session.notify_color_scheme(is_dark);
    }

    /// Forward focus-in / focus-out (`CSI I` / `CSI O`) when Mode 1004 is enabled.
    pub fn send_focus(&self, focused: bool) {
        self.session.send_focus(focused);
    }

    /// Underlying [`rustty::TerminalSession`] handle for read-only snapshotting
    /// and multiplexer helpers.
    pub fn session(&self) -> &TerminalSession {
        &self.session
    }

    /// Send pasted text to the PTY, wrapping in bracketed paste markers when
    /// Mode 2004 is enabled by the running program.
    pub fn paste(&self, text: &str) {
        self.session.send_paste(text);
    }

    /// Scroll the display by `delta` lines (positive = toward older scrollback).
    pub fn scroll(&self, delta: i32) {
        self.session.scroll(delta);
    }

    /// Reset the view to the bottom (live) region — called on input so typing
    /// snaps back from scrollback, matching every real terminal.
    pub fn scroll_to_bottom(&self) {
        self.session.scroll_to_bottom();
    }

    pub fn display_offset(&self) -> usize {
        self.session.display_offset()
    }

    pub fn set_display_offset(&self, offset: usize) {
        self.session.set_display_offset(offset);
    }

    pub fn scroll_to_absolute_line(&self, abs_line: usize) {
        self.session.scroll_to_absolute_line(abs_line);
    }

    pub fn set_clipboard_policy(&self, policy: ClipboardPolicy) {
        self.session.set_clipboard_policy(policy);
    }

    pub fn set_cursor_shape(&self, shape: TermCursorShape) {
        self.session.set_cursor_shape(shape);
    }

    pub fn respond_clipboard_query(&self, selection: &str, text: &str) {
        self.session.respond_to_clipboard_query(selection, text);
    }

    pub fn mark_agent_uses_osc99(&mut self) {
        if self.active_agent().is_some() {
            self.agent_uses_osc99 = true;
        }
    }

    pub fn record_osc99_notification(&mut self, notif: &rustty::DesktopNotification) {
        self.mark_agent_uses_osc99();
        if !notif.id.is_empty() {
            self.osc99_focus_on_activate
                .insert(notif.id.clone(), notif.focus_on_activate);
        }
    }

    pub fn close_osc99_notification(&mut self, notif_id: &str) {
        self.osc99_focus_on_activate.remove(notif_id);
    }

    /// Handle user activation of an `OSC 99` notification, reporting back to the PTY
    /// if `a=report` was requested, and returning whether the terminal should be focused.
    pub fn on_osc99_activated(&mut self, notif_id: &str, button_index: Option<usize>) -> bool {
        let should_focus = self
            .osc99_focus_on_activate
            .remove(notif_id)
            .unwrap_or(true);
        self.session
            .report_notification_activated(notif_id, button_index);
        should_focus
    }

    /// Advance active Kitty graphics animations by `delta_ms` ms; returns `true` if any frame changed.
    pub fn tick_animations(&self, delta_ms: u64) -> bool {
        self.session.tick_animations(delta_ms)
    }

    /// Returns the shortest delay (ms) until the next active Kitty animation frame, if any.
    pub fn next_animation_delay_ms(&self) -> Option<u64> {
        self.session.next_animation_delay_ms()
    }

    pub fn size(&self) -> TermSize {
        self.size
    }

    pub fn full_text(&self) -> String {
        self.session.full_text()
    }

    pub fn prompt_line_indices(&self) -> Vec<usize> {
        self.session.prompt_line_indices()
    }

    pub fn last_exit_code(&self) -> Option<i32> {
        self.session.last_exit_code()
    }

    pub fn last_command_output(&self) -> Option<String> {
        self.session.last_command_output()
    }

    /// Scroll to the previous OSC 133 prompt above the current viewport.
    pub fn jump_prev_prompt(&self) -> bool {
        let abs_top = self.session.with_terminal(|t, _| {
            t.active_screen()
                .scrollback
                .len()
                .saturating_sub(t.display_offset())
        });
        let prompts = self.session.prompt_line_indices();
        // If we are at live bottom (`display_offset == 0`), pick the prompt before
        // the current bottom prompt; otherwise pick the prompt strictly above `abs_top`.
        let target = if self.session.display_offset() == 0 {
            let cur_row = self.session.with_terminal(|t, _| {
                let s = t.active_screen();
                s.scrollback.len() + s.cursor.row
            });
            prompts.into_iter().rfind(|&line| line < cur_row)
        } else {
            prompts.into_iter().rfind(|&line| line < abs_top)
        };
        if let Some(line) = target {
            self.session.scroll_to_absolute_line(line);
            true
        } else {
            false
        }
    }

    /// Scroll to the next OSC 133 prompt below the current viewport (or live bottom).
    pub fn jump_next_prompt(&self) -> bool {
        let (abs_top, rows) = self.session.with_terminal(|t, _| {
            let top = t
                .active_screen()
                .scrollback
                .len()
                .saturating_sub(t.display_offset());
            (top, t.rows())
        });
        let anchor = abs_top + rows / 2;
        if let Some(line) = self.session.next_prompt_line(anchor) {
            self.session.scroll_to_absolute_line(line);
            true
        } else if self.session.display_offset() > 0 {
            self.session.scroll_to_bottom();
            true
        } else {
            false
        }
    }

    pub fn search_matches(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        self.session.search_matches(query, case_sensitive)
    }

    /// Resolve an OSC 8 hyperlink, plain-text URL, existing local `file[:line[:col]]`,
    /// or SSH remote `file[:line[:col]]` (when `remote_ssh_host` is active) at
    /// viewport coordinates `(row, col)`.
    pub fn link_at_viewport(
        &self,
        row: usize,
        col: usize,
        fallback_cwd: &Path,
    ) -> Option<(TermLinkTarget, usize, usize)> {
        if let Some(host) = self.remote_ssh_host.as_deref() {
            return resolve_ssh_link_for_session(
                &self.session,
                host,
                self.remote_ssh_cwd.as_deref(),
                row,
                col,
                self.display_offset(),
            );
        }
        resolve_link_for_session(
            &self.session,
            self.cwd.as_deref(),
            row,
            col,
            self.display_offset(),
            fallback_cwd,
        )
    }

    /// Resolve a link at `(row, col)` using an explicit `display_offset` without
    /// mutating this terminal's scroll position.
    pub fn link_at_viewport_offset(
        &self,
        row: usize,
        col: usize,
        display_offset: usize,
        fallback_cwd: &Path,
    ) -> Option<(TermLinkTarget, usize, usize)> {
        resolve_link_for_session(
            &self.session,
            self.cwd.as_deref(),
            row,
            col,
            display_offset,
            fallback_cwd,
        )
    }

    /// Drain evicted Kitty [`RenderImage`] handles so the painter can free their
    /// GPU sprite atlas tiles via `window.drop_image`.
    pub fn drain_retired_images(&self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut *self.retired_images.lock().unwrap())
    }

    /// Move all cached Kitty images into a returned vec (used when killing a terminal).
    pub fn take_all_cached_images(&self) -> Vec<Arc<RenderImage>> {
        let mut out = self.drain_retired_images();
        let mut cache = self.image_cache.lock().unwrap();
        for (_, entry) in cache.drain() {
            out.push(entry.render_image);
        }
        out
    }

    /// Resize the grid to `columns × screen_lines`, no-op if unchanged. Resizes
    /// both the in-memory grid (with soft-wrap reflow) and the PTY.
    pub fn resize(
        &mut self,
        columns: usize,
        screen_lines: usize,
        cell_width: u16,
        cell_height: u16,
    ) {
        let columns = columns.max(1);
        let screen_lines = screen_lines.max(1);
        if columns == self.size.columns && screen_lines == self.size.screen_lines {
            return;
        }
        self.record_local_interaction();
        self.size = TermSize {
            columns,
            screen_lines,
        };
        let px_w = columns.saturating_mul(cell_width.max(1) as usize);
        let px_h = screen_lines.saturating_mul(cell_height.max(1) as usize);
        self.session.resize(columns, screen_lines, px_w, px_h);
    }

    // --- Mouse selection (grid-based, via rustty's `TerminalSelection`) ---

    /// Begin a text selection at viewport cell `(row, col)`. `side` picks the
    /// half of the cell (so the anchor sits between cells naturally).
    pub fn selection_start(&self, row: usize, col: usize, side: Side) {
        self.session.selection_start(row, col, side);
    }

    /// Extend the in-progress selection to viewport cell `(row, col)`.
    pub fn selection_update(&self, row: usize, col: usize, side: Side) {
        self.session.selection_update(row, col, side);
    }

    pub fn selection_clear(&self) {
        self.session.selection_clear();
    }

    /// The current selection's text, or `None` when there's no (non-empty)
    /// selection.
    pub fn selection_text(&self) -> Option<String> {
        self.session.selection_text()
    }

    /// Build a plain-data snapshot of the visible grid for rendering. `default_fg`
    /// / `default_bg` are the editor theme's terminal colors (`0xRRGGBB`), used
    /// for cells that reference the default foreground/background; `ansi` is the
    /// theme's 16 system colors (see [`DEFAULT_ANSI16`]).
    ///
    /// Reuses the cached snapshot when the terminal generation, theme, and selection
    /// are unchanged, and otherwise re-resolves only rows marked dirty by `rustty`.
    pub fn snapshot(
        &self,
        default_fg: u32,
        default_bg: u32,
        ansi: &[u32; 16],
        bold_is_bright: bool,
    ) -> TermSnapshot {
        let dfg = TerminalRgb::from_hex(default_fg);
        let dbg = TerminalRgb::from_hex(default_bg);
        let sys = ansi.map(TerminalRgb::from_hex);
        let theme_key: SnapshotThemeKey = (default_fg, default_bg, *ansi, bold_is_bright);

        self.session.with_terminal_mut(|term, sel| {
            let live_gen = term.generation();
            let live_offset = term.display_offset();
            let is_sync_frozen = term.modes.synchronized_output;
            let live_cols = term.cols();
            let live_sb = term.active_screen().scrollback.len();
            let live_vp_top = live_sb.saturating_sub(live_offset) as i32;
            let live_selection = sel.and_then(|s| {
                let (start, end) = s.resolved_range(live_cols)?;
                Some(TermSelection {
                    start_row: start.line as i32 - live_vp_top,
                    start_col: start.col,
                    end_row: end.line as i32 - live_vp_top,
                    end_col: end.col,
                    is_block: s.mode == SelectionMode::Block,
                })
            });

            let mut snap_cache_guard = self.snapshot_cache.lock().unwrap();
            if let Some(ref cached) = *snap_cache_guard
                && cached.generation == live_gen
                && cached.display_offset == live_offset
                && cached.was_sync_frozen == is_sync_frozen
                && cached.theme_key == theme_key
                && cached.selection == live_selection
            {
                return cached.snapshot.clone();
            }

            let snap = term.take_snapshot(true);
            let rows = snap.rows;
            let cols = snap.cols;
            let viewport_top = snap.scrollback_count.saturating_sub(snap.display_offset) as i32;
            let selection = sel.and_then(|s| {
                let (start, end) = s.resolved_range(cols)?;
                Some(TermSelection {
                    start_row: start.line as i32 - viewport_top,
                    start_col: start.col,
                    end_row: end.line as i32 - viewport_top,
                    end_col: end.col,
                    is_block: s.mode == SelectionMode::Block,
                })
            });

            let can_incremental = snap_cache_guard.as_ref().is_some_and(|c| {
                c.cols == cols
                    && c.rows == rows
                    && c.display_offset == snap.display_offset
                    && c.is_alternate_screen == snap.is_alternate_screen
                    && c.theme_key == theme_key
                    && c.palette == snap.palette
                    && !is_sync_frozen
                    && !c.was_sync_frozen
                    && snap.display_offset == 0
            });

            let (mut row_cells, mut row_scaled_texts, mut prompt_marks, mut row_line_sizes) =
                if can_incremental {
                    let prev = snap_cache_guard.take().unwrap();
                    (
                        prev.row_cells,
                        prev.row_scaled_texts,
                        prev.prompt_marks,
                        prev.row_line_sizes,
                    )
                } else {
                    (
                        vec![Vec::new(); rows],
                        vec![Vec::new(); rows],
                        vec![None; rows],
                        vec![TermLineSize::Single; rows],
                    )
                };

            for (r, row) in snap.lines.iter().enumerate().take(rows) {
                if can_incremental && !row.dirty {
                    continue;
                }
                resolve_viewport_row(
                    r,
                    row,
                    cols,
                    rows,
                    &snap,
                    &sys,
                    dfg,
                    dbg,
                    bold_is_bright,
                    &mut row_cells[r],
                    &mut row_scaled_texts[r],
                );
                prompt_marks[r] = match row.prompt_mark {
                    Some(PromptMark::PromptStart) => match row.command_exit_code {
                        Some(0) => Some(TermPromptMark::Success),
                        Some(code) => Some(TermPromptMark::Failure(code)),
                        None => Some(TermPromptMark::Prompt),
                    },
                    _ => None,
                };
                row_line_sizes[r] = row.line_size;
            }

            let total_cells: usize = row_cells.iter().map(Vec::len).sum();
            let mut cells = Vec::with_capacity(total_cells);
            for rc in &row_cells {
                cells.extend(rc.iter().cloned());
            }
            let total_scaled: usize = row_scaled_texts.iter().map(Vec::len).sum();
            let mut scaled_texts = Vec::with_capacity(total_scaled);
            for rs in &row_scaled_texts {
                scaled_texts.extend(rs.iter().cloned());
            }

            let cursor = if !snap.cursor.visible {
                None
            } else {
                let crow = snap.cursor.row + snap.display_offset;
                let ccol = snap.cursor.col;
                if crow < rows && ccol < cols {
                    Some(TermCursor {
                        col: ccol,
                        row: crow,
                        shape: snap.cursor.shape,
                    })
                } else {
                    None
                }
            };

            // Sync Kitty / iTerm2 Graphics image cache and resolve visible placements.
            let mut images = Vec::new();
            {
                let mut cache = self.image_cache.lock().unwrap();
                let mut retired = self.retired_images.lock().unwrap();
                cache.retain(|(id, _crop), entry| {
                    let keep = snap
                        .graphics
                        .images
                        .get(id)
                        .is_some_and(|img| img.revision == entry.revision);
                    if !keep {
                        retired.push(entry.render_image.clone());
                    }
                    keep
                });
                for pl in &snap.graphics.placements {
                    if pl.is_virtual || pl.is_alternate_screen != snap.is_alternate_screen {
                        continue;
                    }
                    let Some(img) = snap.graphics.images.get(&pl.image_id) else {
                        continue;
                    };
                    let crop = (pl.src_x, pl.src_y, pl.src_w, pl.src_h);
                    let cache_key = (pl.image_id, crop);
                    let cached = match cache.get(&cache_key) {
                        Some(entry) if entry.revision == img.revision => entry,
                        _ => {
                            let Some(decoded) = decode_kitty_image(img, crop) else {
                                continue;
                            };
                            cache.insert(cache_key, decoded);
                            cache.get(&cache_key).unwrap()
                        }
                    };
                    let vrow = if snap.is_alternate_screen {
                        pl.row as i32
                    } else {
                        let evicted_delta =
                            snap.scrollback_evicted.saturating_sub(pl.evicted_base) as i32;
                        pl.row as i32 - evicted_delta - viewport_top
                    };
                    images.push(TermImagePlacement {
                        image: cached.render_image.clone(),
                        row: vrow,
                        col: pl.col,
                        columns: pl.columns,
                        rows: pl.rows,
                        pixel_width: cached.pixel_width,
                        pixel_height: cached.pixel_height,
                        cell_x_offset: pl.cell_x_offset,
                        cell_y_offset: pl.cell_y_offset,
                        z_index: pl.z_index,
                    });
                }

                // Resolve virtual Kitty Unicode placeholder (`U=1`) cell runs.
                for run in snap.resolve_unicode_placeholders() {
                    let Some(img) = snap.graphics.images.get(&run.image_id) else {
                        continue;
                    };
                    let crop = (run.src_x, run.src_y, run.src_w, run.src_h);
                    let cache_key = (run.image_id, crop);
                    let cached = match cache.get(&cache_key) {
                        Some(entry) if entry.revision == img.revision => entry,
                        _ => {
                            let Some(decoded) = decode_kitty_image(img, crop) else {
                                continue;
                            };
                            cache.insert(cache_key, decoded);
                            cache.get(&cache_key).unwrap()
                        }
                    };
                    images.push(TermImagePlacement {
                        image: cached.render_image.clone(),
                        row: run.viewport_row as i32,
                        col: run.viewport_col,
                        columns: Some(run.columns),
                        rows: Some(run.rows),
                        pixel_width: cached.pixel_width,
                        pixel_height: cached.pixel_height,
                        cell_x_offset: 0,
                        cell_y_offset: 0,
                        z_index: run.z_index,
                    });
                }
            }

            let out = TermSnapshot {
                cols,
                rows,
                cells,
                row_line_sizes: row_line_sizes.clone(),
                scaled_texts,
                cursor,
                selection,
                prompt_marks: prompt_marks.clone(),
                images,
                display_offset: snap.display_offset,
                scrollback_count: snap.scrollback_count,
            };

            *snap_cache_guard = Some(CachedTermSnapshot {
                generation: live_gen,
                display_offset: snap.display_offset,
                is_alternate_screen: snap.is_alternate_screen,
                was_sync_frozen: is_sync_frozen,
                cols,
                rows,
                theme_key,
                palette: snap.palette,
                row_cells,
                row_scaled_texts,
                prompt_marks,
                row_line_sizes,
                selection,
                snapshot: out.clone(),
            });

            out
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_viewport_row(
    r: usize,
    row: &rustty::GridRow,
    cols: usize,
    rows: usize,
    snap: &rustty::TerminalSnapshot,
    sys: &[TerminalRgb; 16],
    dfg: TerminalRgb,
    dbg: TerminalRgb,
    bold_is_bright: bool,
    out_cells: &mut Vec<TermCell>,
    out_scaled: &mut Vec<TermScaledText>,
) {
    out_cells.clear();
    out_scaled.clear();
    for (c, &cell) in row.cells.iter().enumerate().take(cols) {
        if cell.is_wide_spacer()
            || cell.is_scaled_spacer()
            || rustty::is_placeholder_cell(cell, &snap.graphemes)
        {
            continue;
        }
        let style = snap.styles.get(cell.style_id);
        let fg_color = resolve_bold_fg_color(
            style.foreground,
            style.flags.contains(StyleFlags::BOLD),
            bold_is_bright,
        );
        let mut fg_rgb = snap
            .palette
            .resolve_with_host_theme(fg_color, true, sys, dfg, dbg);
        let mut bg_rgb =
            snap.palette
                .resolve_with_host_theme(style.background, false, sys, dfg, dbg);
        if style.flags.contains(StyleFlags::INVERSE) {
            std::mem::swap(&mut fg_rgb, &mut bg_rgb);
        }
        if style.flags.contains(StyleFlags::FAINT) {
            fg_rgb = fg_rgb.dim();
        }
        let paint_bg = bg_rgb != dbg;
        let underline_style = style.underline_style;
        let underline_color = if underline_style != TermUnderline::None
            && style.underline_color != TerminalColor::Default
        {
            Some(
                snap.palette
                    .resolve_with_host_theme(style.underline_color, true, sys, dfg, dbg)
                    .to_hex(),
            )
        } else {
            None
        };
        let strikethrough = style.flags.contains(StyleFlags::STRIKETHROUGH);
        let has_hyperlink = cell.hyperlink_id != 0;

        if cell.is_scaled_lead() {
            if let Some(run) = snap.scaled_runs.get(cell.codepoint)
                && !style.flags.contains(StyleFlags::INVISIBLE)
            {
                let span_cols = (run.span_cols as usize).min(cols.saturating_sub(c)).max(1);
                let span_rows = (run.span_rows as usize).min(rows.saturating_sub(r)).max(1);
                out_scaled.push(TermScaledText {
                    row: r,
                    col: c,
                    span_cols,
                    span_rows,
                    text: run.text.clone(),
                    font_scale: run.font_scale(),
                    v_align: run.v_align,
                    h_align: run.h_align,
                    fg: fg_rgb.to_hex(),
                    bg: paint_bg.then(|| bg_rgb.to_hex()),
                    bold: style.flags.contains(StyleFlags::BOLD),
                    italic: style.flags.contains(StyleFlags::ITALIC),
                    underline_style,
                    underline_color,
                    strikethrough,
                });
            }
            continue;
        }

        let (ch, grapheme) = if cell.is_empty() || style.flags.contains(StyleFlags::INVISIBLE) {
            (' ', None)
        } else if cell.flags.contains(CellFlags::HAS_GRAPHEME) {
            let cluster = snap.graphemes.get(cell.codepoint);
            let first = cluster.chars().next().unwrap_or(' ');
            let g = (cluster.chars().count() > 1).then(|| cluster.to_string());
            (first, g)
        } else {
            (char::from_u32(cell.codepoint).unwrap_or(' '), None)
        };

        if ch == ' '
            && grapheme.is_none()
            && !paint_bg
            && underline_style == TermUnderline::None
            && !strikethrough
            && !has_hyperlink
        {
            continue;
        }
        out_cells.push(TermCell {
            col: c,
            row: r,
            ch,
            grapheme,
            fg: fg_rgb.to_hex(),
            bg: paint_bg.then(|| bg_rgb.to_hex()),
            bold: style.flags.contains(StyleFlags::BOLD),
            italic: style.flags.contains(StyleFlags::ITALIC),
            underline_style,
            underline_color,
            strikethrough,
            has_hyperlink,
            wide: cell.is_wide(),
        });
    }
}

/// Resolve an OSC 8 hyperlink, plain-text URL, or existing `file[:line[:col]]`
/// path on `session` at viewport coordinates `(row, col)` and an explicit
/// `display_offset`, without mutating the session's scroll position.
pub fn resolve_link_for_session(
    session: &TerminalSession,
    cwd: Option<&Path>,
    row: usize,
    col: usize,
    display_offset: usize,
    fallback_cwd: &Path,
) -> Option<(TermLinkTarget, usize, usize)> {
    let abs_line = session.with_terminal(|t, _| {
        let scr = t.active_screen();
        let off = display_offset.min(scr.scrollback.len());
        let top = scr.scrollback.len().saturating_sub(off);
        let line = top + row;
        (line < scr.total_lines()).then_some(line)
    })?;
    if let Some((url, start, end)) = session.url_at(GridPoint::new(abs_line, col)) {
        if let Some(path) = parse_file_url(&url) {
            return Some((
                TermLinkTarget::File {
                    path,
                    line: None,
                    col: None,
                },
                start,
                end,
            ));
        }
        return Some((TermLinkTarget::Url(url), start, end));
    }
    let (text, char_cols) = session.row_plain_text_with_cols(abs_line)?;
    let base_dir = cwd.unwrap_or(fallback_cwd);
    detect_file_ref_at(&text, &char_cols, col, base_dir)
}

/// Compute a read-only OSC 133 prompt navigation result (`direction < 0` for
/// previous prompt, `direction > 0` for next prompt, `0` for last command
/// output) for `session` at `current_display_offset`, returning
/// `(target_display_offset, copied_output, status_message)`.
pub fn prompt_nav_for_session(
    session: &TerminalSession,
    direction: i8,
    current_display_offset: usize,
) -> (Option<usize>, Option<String>, Option<String>) {
    if direction == 0 {
        return match session.last_command_output() {
            Some(text) if !text.is_empty() => (None, Some(text), None),
            Some(_) => (None, None, Some("Last command produced no output".into())),
            None => (
                None,
                None,
                Some("No semantic prompt marks in terminal".into()),
            ),
        };
    }
    let (sb_len, rows, cursor_row) = session.with_terminal(|t, _| {
        let s = t.active_screen();
        (s.scrollback.len(), t.rows(), s.cursor.row)
    });
    let off = current_display_offset.min(sb_len);
    let abs_top = sb_len.saturating_sub(off);
    let prompts = session.prompt_line_indices();
    if direction < 0 {
        let target = if off == 0 {
            let cur_row = sb_len + cursor_row;
            prompts.into_iter().rfind(|&line| line < cur_row)
        } else {
            prompts.into_iter().rfind(|&line| line < abs_top)
        };
        if let Some(line) = target {
            let new_off = sb_len.saturating_sub(line).min(sb_len);
            (Some(new_off), None, None)
        } else {
            (None, None, Some("No earlier prompt".into()))
        }
    } else {
        let anchor = abs_top + rows / 2;
        if let Some(line) = prompts.into_iter().find(|&l| l > anchor) {
            let new_off = sb_len.saturating_sub(line).min(sb_len);
            (Some(new_off), None, None)
        } else if off > 0 {
            (Some(0), None, None)
        } else {
            (None, None, Some("No later prompt".into()))
        }
    }
}

/// Encode a [`KittyImage`] (`Png`, `Rgba32`, or `Rgb24`) as PNG bytes suitable
/// for serving over `/v1/blobs/{sha256}`. Returns `(png_bytes, width, height)`.
pub fn encode_kitty_image_png(img: &KittyImage) -> Option<(Vec<u8>, u32, u32)> {
    let (format, pixel_width, pixel_height, data) = img.active_frame_data();
    match format {
        KittyImageFormat::Png => {
            let (w, h) = if pixel_width > 0 && pixel_height > 0 {
                (pixel_width as u32, pixel_height as u32)
            } else {
                let decoded = image::load_from_memory(data).ok()?;
                (decoded.width(), decoded.height())
            };
            Some((data.to_vec(), w, h))
        }
        KittyImageFormat::Encoded => {
            let decoded = image::load_from_memory(data).ok()?;
            let (w, h) = (decoded.width(), decoded.height());
            let mut out = std::io::Cursor::new(Vec::new());
            decoded.write_to(&mut out, image::ImageFormat::Png).ok()?;
            Some((out.into_inner(), w, h))
        }
        KittyImageFormat::Rgba32 => {
            let w = u32::try_from(pixel_width).ok()?;
            let h = u32::try_from(pixel_height).ok()?;
            if w == 0 || h == 0 || data.len() < (w as usize) * (h as usize) * 4 {
                return None;
            }
            let buf =
                image::RgbaImage::from_raw(w, h, data[..(w as usize) * (h as usize) * 4].to_vec())?;
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(buf)
                .write_to(&mut out, image::ImageFormat::Png)
                .ok()?;
            Some((out.into_inner(), w, h))
        }
        KittyImageFormat::Rgb24 => {
            let w = u32::try_from(pixel_width).ok()?;
            let h = u32::try_from(pixel_height).ok()?;
            if w == 0 || h == 0 || data.len() < (w as usize) * (h as usize) * 3 {
                return None;
            }
            let buf =
                image::RgbImage::from_raw(w, h, data[..(w as usize) * (h as usize) * 3].to_vec())?;
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(buf)
                .write_to(&mut out, image::ImageFormat::Png)
                .ok()?;
            Some((out.into_inner(), w, h))
        }
    }
}

/// Decode a [`KittyImage`] (`Png`, `Encoded`, `Rgba32`, or `Rgb24`) into a BGRA8 GPUI [`RenderImage`],
/// applying an optional `(src_x, src_y, src_w, src_h)` pixel crop rectangle.
fn decode_kitty_image(img: &KittyImage, crop: (u32, u32, u32, u32)) -> Option<CachedKittyImage> {
    let (format, pixel_width, pixel_height, data) = img.active_frame_data();
    let mut rgba: image::RgbaImage = match format {
        KittyImageFormat::Png | KittyImageFormat::Encoded => {
            image::load_from_memory(data).ok()?.into_rgba8()
        }
        KittyImageFormat::Rgba32 => {
            let w = u32::try_from(pixel_width).ok()?;
            let h = u32::try_from(pixel_height).ok()?;
            let needed = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            if w == 0 || h == 0 || data.len() < needed {
                return None;
            }
            image::RgbaImage::from_raw(w, h, data[..needed].to_vec())?
        }
        KittyImageFormat::Rgb24 => {
            let w = u32::try_from(pixel_width).ok()?;
            let h = u32::try_from(pixel_height).ok()?;
            let needed = (w as usize).checked_mul(h as usize)?.checked_mul(3)?;
            if w == 0 || h == 0 || data.len() < needed {
                return None;
            }
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for chunk in data[..needed].as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            image::RgbaImage::from_raw(w, h, out)?
        }
    };
    let (src_x, src_y, src_w, src_h) = crop;
    if src_x > 0 || src_y > 0 || src_w > 0 || src_h > 0 {
        let (img_w, img_h) = rgba.dimensions();
        let x0 = src_x.min(img_w);
        let y0 = src_y.min(img_h);
        let cw = if src_w > 0 {
            src_w.min(img_w.saturating_sub(x0))
        } else {
            img_w.saturating_sub(x0)
        };
        let ch = if src_h > 0 {
            src_h.min(img_h.saturating_sub(y0))
        } else {
            img_h.saturating_sub(y0)
        };
        if cw == 0 || ch == 0 {
            return None;
        }
        rgba = image::imageops::crop_imm(&rgba, x0, y0, cw, ch).to_image();
    }
    let (pixel_width, pixel_height) = rgba.dimensions();
    let mut bgra = rgba;
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let frame = image::Frame::new(bgra);
    Some(CachedKittyImage {
        revision: img.revision,
        render_image: Arc::new(RenderImage::new(vec![frame])),
        pixel_width,
        pixel_height,
    })
}

/// Convert a local `file://` URL to a [`PathBuf`].
fn parse_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path_str = if rest.starts_with('/') {
        rest
    } else if rest.starts_with("localhost/") {
        &rest["localhost".len()..]
    } else {
        let idx = rest.find('/')?;
        &rest[idx..]
    };
    let mut out = Vec::with_capacity(path_str.len());
    let bytes = path_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(s, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    let p = PathBuf::from(decoded);
    p.exists().then_some(p)
}

/// Detect an existing `file[:line[:col]]` reference under grid column `col` in a row.
pub(crate) fn detect_file_ref_at(
    text: &str,
    char_cols: &[usize],
    col: usize,
    base_dir: &Path,
) -> Option<(TermLinkTarget, usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || char_cols.len() != chars.len() {
        return None;
    }
    let center = char_cols.iter().position(|&c| c == col).or_else(|| {
        // Only match the trailing half (`c + 1`) of a double-width character.
        char_cols.iter().enumerate().position(|(idx, &c)| {
            c + 1 == col && char_cols.get(idx + 1).is_none_or(|&next| next > c + 1)
        })
    })?;
    if chars[center].is_whitespace() {
        return None;
    }
    let mut start = center;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = center;
    while end + 1 < chars.len() && !chars[end + 1].is_whitespace() {
        end += 1;
    }
    // Trim surrounding punctuation common in compiler diagnostics and quotes.
    while start <= end
        && matches!(
            chars[start],
            '"' | '\'' | '`' | '(' | '[' | '{' | '<' | ',' | ';'
        )
    {
        start += 1;
    }
    while end >= start
        && matches!(
            chars[end],
            '"' | '\'' | '`' | ')' | ']' | '}' | '>' | ',' | ';' | ':' | '.'
        )
    {
        if end == 0 {
            return None;
        }
        end -= 1;
    }
    if start > end {
        return None;
    }
    let token: String = chars[start..=end].iter().collect();
    let (raw_path, line, col_num) = split_path_line_col(&token);
    if raw_path.is_empty() || (!raw_path.contains('/') && !raw_path.contains('.')) {
        return None;
    }
    let candidate = if let Some(rest) = raw_path.strip_prefix("~/") {
        crate::runtime::home_dir()?.join(rest)
    } else {
        let p = Path::new(raw_path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        }
    };
    if !candidate.is_file() {
        return None;
    }
    Some((
        TermLinkTarget::File {
            path: candidate,
            line,
            col: col_num,
        },
        char_cols[start],
        char_cols[end],
    ))
}

/// Resolve an OSC 8 hyperlink, plain-text URL, or plausible remote `file[:line[:col]]`
/// path inside a terminal that has SSH'd into `ssh_host` (routing file clicks through
/// Macros's `/ssh:<host>:<path>` remote file handler).
pub fn resolve_ssh_link_for_session(
    session: &TerminalSession,
    ssh_host: &str,
    remote_cwd: Option<&str>,
    row: usize,
    col: usize,
    display_offset: usize,
) -> Option<(TermLinkTarget, usize, usize)> {
    let abs_line = session.with_terminal(|t, _| {
        let scr = t.active_screen();
        let off = display_offset.min(scr.scrollback.len());
        let top = scr.scrollback.len().saturating_sub(off);
        let line = top + row;
        (line < scr.total_lines()).then_some(line)
    })?;
    if let Some((url, start, end)) = session.url_at(GridPoint::new(abs_line, col)) {
        if let Some(rest) = url.strip_prefix("file://")
            && let Some(slash) = rest.find('/')
        {
            let remote_path = &rest[slash..];
            return Some((
                TermLinkTarget::File {
                    path: PathBuf::from(format!("/ssh:{ssh_host}:{remote_path}")),
                    line: None,
                    col: None,
                },
                start,
                end,
            ));
        }
        return Some((TermLinkTarget::Url(url), start, end));
    }
    let (text, char_cols) = session.row_plain_text_with_cols(abs_line)?;
    detect_ssh_file_ref_at(&text, &char_cols, col, ssh_host, remote_cwd.unwrap_or("/"))
}

/// Detect a plausible remote `file[:line[:col]]` reference under `col` when
/// connected to `ssh_host` over SSH (cannot stat locally, so requires an
/// explicit path separator, file extension, or `:line` suffix).
pub(crate) fn detect_ssh_file_ref_at(
    text: &str,
    char_cols: &[usize],
    col: usize,
    ssh_host: &str,
    remote_cwd: &str,
) -> Option<(TermLinkTarget, usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || char_cols.len() != chars.len() {
        return None;
    }
    let center = char_cols.iter().position(|&c| c == col).or_else(|| {
        char_cols.iter().enumerate().position(|(idx, &c)| {
            c + 1 == col && char_cols.get(idx + 1).is_none_or(|&next| next > c + 1)
        })
    })?;
    if chars[center].is_whitespace() {
        return None;
    }
    let mut start = center;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = center;
    while end + 1 < chars.len() && !chars[end + 1].is_whitespace() {
        end += 1;
    }
    while start <= end
        && matches!(
            chars[start],
            '"' | '\'' | '`' | '(' | '[' | '{' | '<' | ',' | ';'
        )
    {
        start += 1;
    }
    while end >= start
        && matches!(
            chars[end],
            '"' | '\'' | '`' | ')' | ']' | '}' | '>' | ',' | ';' | ':' | '.'
        )
    {
        if end == 0 {
            return None;
        }
        end -= 1;
    }
    if start > end {
        return None;
    }
    let token: String = chars[start..=end].iter().collect();
    let (raw_path, line, col_num) = split_path_line_col(&token);
    if raw_path.is_empty()
        || raw_path.starts_with('-')
        || raw_path.contains("://")
        || (!raw_path.contains('/') && !raw_path.contains('.') && line.is_none())
    {
        return None;
    }
    let resolved = resolve_remote_posix_path(remote_cwd, raw_path);
    Some((
        TermLinkTarget::File {
            path: PathBuf::from(format!("/ssh:{ssh_host}:{resolved}")),
            line,
            col: col_num,
        },
        char_cols[start],
        char_cols[end],
    ))
}

/// Resolve a POSIX path `raw` against a remote working directory `cwd`.
pub(crate) fn resolve_remote_posix_path(cwd: &str, raw: &str) -> String {
    if raw.starts_with('/') || raw.starts_with("~/") || raw == "~" {
        return raw.to_string();
    }
    let base = cwd.trim_end_matches('/');
    if base.is_empty() {
        format!("/{raw}")
    } else {
        format!("{base}/{raw}")
    }
}

/// Split `path[:line[:col]]` from the right (preserving Windows drive letters like `C:\...`).
pub(crate) fn split_path_line_col(token: &str) -> (&str, Option<usize>, Option<usize>) {
    let mut parts = token.rsplitn(3, ':');
    let last = parts.next().unwrap_or("");
    let Some(mid) = parts.next() else {
        return (token, None, None);
    };
    if let Ok(n1) = last.parse::<usize>()
        && n1 > 0
    {
        if let Some(head) = parts.next()
            && !head.is_empty()
            && let Ok(n2) = mid.parse::<usize>()
            && n2 > 0
        {
            return (head, Some(n2), Some(n1));
        }
        if !mid.is_empty() {
            return (mid, Some(n1), None);
        }
    }
    (token, None, None)
}

/// A plain-data render snapshot of the visible terminal grid — decoupled from
/// the backend so `element/terminal.rs` stays backend-agnostic.
#[derive(Clone)]
pub struct TermSnapshot {
    pub cols: usize,
    pub rows: usize,
    /// Only the cells worth drawing (non-blank glyph, non-default background, or
    /// underline). Everything else is the terminal background.
    pub cells: Vec<TermCell>,
    /// Per-row DEC VT100 line-size attribute (`DECSWL` / `DECDWL` / `DECDHL`).
    pub row_line_sizes: Vec<TermLineSize>,
    /// Visible Kitty `OSC 66` scaled text blocks.
    pub scaled_texts: Vec<TermScaledText>,
    pub cursor: Option<TermCursor>,
    /// The active mouse selection, if any (viewport rows; may extend off-screen).
    pub selection: Option<TermSelection>,
    /// Optional OSC 133 semantic prompt mark per visible row (`0..rows`).
    pub prompt_marks: Vec<Option<TermPromptMark>>,
    /// Visible Kitty Graphics Protocol image placements.
    pub images: Vec<TermImagePlacement>,
    /// Lines scrolled back into scrollback (`0` = live bottom).
    pub display_offset: usize,
    /// Total scrollback lines available above the live screen.
    pub scrollback_count: usize,
}

/// One Kitty `OSC 66` scaled text block anchored at `(row, col)` spanning `span_cols × span_rows`.
#[derive(Clone)]
pub struct TermScaledText {
    pub row: usize,
    pub col: usize,
    pub span_cols: usize,
    pub span_rows: usize,
    pub text: String,
    pub font_scale: f32,
    pub v_align: u8,
    pub h_align: u8,
    pub fg: u32,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline_style: TermUnderline,
    pub underline_color: Option<u32>,
    pub strikethrough: bool,
}

/// A selection region in viewport coordinates. Rows are `i32` because the
/// selection may start above or end below the visible area when scrolled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSelection {
    pub start_row: i32,
    pub start_col: usize,
    pub end_row: i32,
    pub end_col: usize,
    pub is_block: bool,
}

/// One drawable terminal cell at grid position `(col, row)`.
#[derive(Clone)]
pub struct TermCell {
    pub col: usize,
    pub row: usize,
    pub ch: char,
    /// Full multi-scalar grapheme cluster (combining marks, ZWJ emoji, flags)
    /// when the cell holds more than a single scalar; `None` for single-scalar cells.
    pub grapheme: Option<String>,
    /// Foreground color, `0xRRGGBB`.
    pub fg: u32,
    /// Background color, `0xRRGGBB`; `None` means the default terminal background.
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline_style: TermUnderline,
    /// Optional explicit SGR 58 underline color (`0xRRGGBB`); `None` uses `fg`.
    pub underline_color: Option<u32>,
    pub strikethrough: bool,
    pub has_hyperlink: bool,
    /// A double-width (CJK/emoji) glyph: it owns this column *and* the next,
    /// whose spacer cell is omitted from the snapshot.
    pub wide: bool,
}

#[derive(Clone, Copy)]
pub struct TermCursor {
    pub col: usize,
    pub row: usize,
    /// Cursor shape (`Block`, `Bar`, or `Underline`).
    pub shape: TermCursorShape,
}

/// The 16 system colors used when a theme sets no `terminal-color-N` face —
/// VS Code's terminal palette, legible on both dark and light backgrounds.
pub const DEFAULT_ANSI16: [u32; 16] = [
    0x000000, // 0 black
    0xcd3131, // 1 red
    0x0dbc79, // 2 green
    0xe5e510, // 3 yellow
    0x2472c8, // 4 blue
    0xbc3fbc, // 5 magenta
    0x11a8cd, // 6 cyan
    0xe5e5e5, // 7 white
    0x666666, // 8 bright black
    0xf14c4c, // 9 bright red
    0x23d18b, // 10 bright green
    0xf5f543, // 11 bright yellow
    0x3b8eea, // 12 bright blue
    0xd670d6, // 13 bright magenta
    0x29b8db, // 14 bright cyan
    0xffffff, // 15 bright white
];

#[cfg(test)]
mod tests {
    use rustty::{ColorPalette, TerminalColor};

    use super::*;

    /// The xterm palette ramps are correct at a few known points.
    #[test]
    fn ansi256_palette_points() {
        let pal = ColorPalette::default_256_palette();
        assert_eq!(pal[16], TerminalRgb::new(0, 0, 0));
        assert_eq!(pal[231], TerminalRgb::new(255, 255, 255));
        assert_eq!(pal[232], TerminalRgb::new(8, 8, 8));
        assert_eq!(
            pal[255],
            TerminalRgb::new(8 + 23 * 10, 8 + 23 * 10, 8 + 23 * 10)
        );
    }

    /// System colors 0–15 come from the theme palette, an OSC 4 override still
    /// wins, and 16+ use the xterm cube.
    #[test]
    fn theme_palette_resolves_system_colors() {
        let mut sys = [TerminalRgb::new(0, 0, 0); 16];
        sys[1] = TerminalRgb::new(0xf1, 0x4c, 0x4c);
        let mut palette = ColorPalette::default();
        let (fg, bg) = (TerminalRgb::new(1, 2, 3), TerminalRgb::new(4, 5, 6));
        let r = |c, pal: &ColorPalette| pal.resolve_with_host_theme(c, true, &sys, fg, bg);
        assert_eq!(r(TerminalColor::Palette(1), &palette), sys[1]);
        assert_eq!(r(TerminalColor::Palette(1), &palette).dim(), sys[1].dim());
        assert_eq!(
            r(TerminalColor::Palette(196), &palette),
            TerminalRgb::new(255, 0, 0)
        );
        palette.set_override(1, TerminalRgb::new(9, 9, 9));
        assert_eq!(
            r(TerminalColor::Palette(1), &palette),
            TerminalRgb::new(9, 9, 9)
        );
    }

    /// End-to-end: spawn a real shell, run a command, and confirm its output
    /// reaches the grid snapshot — exercises PTY + parser + grid + snapshot.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn shell_output_lands_in_grid() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            1,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "printf ZXCV".to_string()],
            )),
            None,
            &Default::default(),
            TerminalLaunchConfig {
                shell_integration: false,
                ..TerminalLaunchConfig::default()
            },
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut found = String::new();
        while std::time::Instant::now() < deadline {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16, false);
            found = snap.cells.iter().map(|c| c.ch).collect();
            if found.contains("ZXCV") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            found.contains("ZXCV"),
            "expected shell output in grid, got {found:?}"
        );
    }

    /// A DA1 query (`\e[c`) gets answered over the PTY — fish 4 stalls 10s at
    /// startup without the reply.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn device_attribute_query_is_answered() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            3,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/bash".to_string(),
                vec![
                    "-c".to_string(),
                    "stty -echo -icanon; printf '\\e[c'; IFS= read -rs -d c -t 3 r && printf DA1OK"
                        .to_string(),
                ],
            )),
            None,
            &Default::default(),
            TerminalLaunchConfig {
                shell_integration: false,
                ..TerminalLaunchConfig::default()
            },
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut found = String::new();
        while std::time::Instant::now() < deadline {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16, false);
            found = snap.cells.iter().map(|c| c.ch).collect();
            if found.contains("DA1OK") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(found.contains("DA1OK"), "no DA1 reply; grid was {found:?}");
    }

    /// A grid selection extracts the selected text — drives `selection_*`.
    #[test]
    #[ignore = "real-PTY integration test; run locally with --ignored"]
    fn selection_extracts_text() {
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let term = Terminal::new(
            2,
            "*t*".to_string(),
            40,
            10,
            8,
            16,
            Some((
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "printf ABCD".to_string()],
            )),
            None,
            &Default::default(),
            TerminalLaunchConfig {
                shell_integration: false,
                ..TerminalLaunchConfig::default()
            },
            tx,
        )
        .expect("spawn pty");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let snap = term.snapshot(0xffffff, 0x000000, &DEFAULT_ANSI16, false);
            let row0: String = snap.cells.iter().map(|c| c.ch).collect();
            if row0.contains("ABCD") || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        term.selection_start(0, 0, Side::Left);
        term.selection_update(0, 3, Side::Right);
        let text = term.selection_text().unwrap_or_default();
        assert!(text.contains("ABCD"), "selection text was {text:?}");

        term.selection_clear();
        assert_eq!(term.selection_text(), None);
    }

    #[test]
    fn clipboard_policy_parsing() {
        assert_eq!(
            parse_clipboard_policy("write-only"),
            ClipboardPolicy::WriteOnly
        );
        assert_eq!(parse_clipboard_policy("allow"), ClipboardPolicy::Allow);
        assert_eq!(parse_clipboard_policy("DENY"), ClipboardPolicy::Deny);
        assert_eq!(
            parse_clipboard_policy("unknown"),
            ClipboardPolicy::WriteOnly
        );
    }

    #[test]
    fn cursor_shape_parsing() {
        assert_eq!(parse_cursor_shape("block"), TermCursorShape::Block);
        assert_eq!(parse_cursor_shape("bar"), TermCursorShape::Bar);
        assert_eq!(parse_cursor_shape("BEAM"), TermCursorShape::Bar);
        assert_eq!(parse_cursor_shape("underline"), TermCursorShape::Underline);
        assert_eq!(parse_cursor_shape("unknown"), TermCursorShape::Block);
    }

    #[test]
    fn bold_is_bright_promotes_only_ansi_0_to_7() {
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(1), true, true),
            TerminalColor::Palette(9)
        );
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(7), true, true),
            TerminalColor::Palette(15)
        );
        // Bright colors (8..=15), 256-palette colors, default, and non-bold cells are unchanged.
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(9), true, true),
            TerminalColor::Palette(9)
        );
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(196), true, true),
            TerminalColor::Palette(196)
        );
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(1), false, true),
            TerminalColor::Palette(1)
        );
        assert_eq!(
            resolve_bold_fg_color(TerminalColor::Palette(1), true, false),
            TerminalColor::Palette(1)
        );
    }

    #[test]
    fn build_shell_command_respects_custom_shell_and_login_option() {
        let mut launch = TerminalLaunchConfig {
            shell: "/bin/sh".to_string(),
            login_shell: false,
            shell_integration: false,
            ..TerminalLaunchConfig::default()
        };
        let cmd = build_shell_command(None, &launch, None, HashMap::new());
        assert_eq!(cmd.executable, "/bin/sh");
        assert!(cmd.arguments.is_empty());

        launch.login_shell = true;
        let cmd = build_shell_command(None, &launch, None, HashMap::new());
        assert_eq!(cmd.executable, "/bin/sh");
        #[cfg(unix)]
        assert_eq!(cmd.arguments, vec!["-l".to_string()]);

        // Explicit program overrides `terminal-shell`.
        let cmd = build_shell_command(
            Some(("htop".to_string(), vec!["-d".to_string(), "5".to_string()])),
            &launch,
            None,
            HashMap::new(),
        );
        assert_eq!(cmd.executable, "htop");
        assert_eq!(cmd.arguments, vec!["-d".to_string(), "5".to_string()]);
    }

    #[test]
    fn launch_config_reads_settings_and_falls_back_on_blank_term() {
        let mut settings = crate::settings::Settings::default();
        settings.set(
            "terminal-scrollback".into(),
            crate::settings::OptionValue::Int(25_000),
        );
        settings.set(
            "terminal-shell".into(),
            crate::settings::OptionValue::Str("/opt/homebrew/bin/fish".into()),
        );
        settings.set(
            "terminal-login-shell".into(),
            crate::settings::OptionValue::Bool(false),
        );
        settings.set(
            "terminal-term".into(),
            crate::settings::OptionValue::Str("   ".into()),
        );
        settings.set(
            "terminal-cursor-style".into(),
            crate::settings::OptionValue::Str("underline".into()),
        );
        settings.set(
            "terminal-bold-is-bright".into(),
            crate::settings::OptionValue::Bool(true),
        );
        settings.set(
            "terminal-shell-integration".into(),
            crate::settings::OptionValue::Bool(false),
        );
        settings.set(
            "terminal-clipboard-policy".into(),
            crate::settings::OptionValue::Str("deny".into()),
        );

        let launch = TerminalLaunchConfig::from_settings(&settings);
        assert_eq!(launch.scrollback, 25_000);
        assert_eq!(launch.shell, "/opt/homebrew/bin/fish");
        assert!(!launch.login_shell);
        assert_eq!(launch.effective_term(), "xterm-256color");
        assert_eq!(launch.cursor_shape, TermCursorShape::Underline);
        assert!(launch.bold_is_bright);
        assert!(!launch.shell_integration);
        assert_eq!(launch.clipboard_policy, ClipboardPolicy::Deny);
        assert_eq!(launch.tab_group_id, None);
    }

    #[test]
    fn terminal_env_exposes_terminal_id_and_tab_group_id() {
        let launch_with_group = TerminalLaunchConfig {
            tab_group_id: Some(7),
            ..TerminalLaunchConfig::default()
        };
        let env = build_terminal_env(
            42,
            "xterm-256color",
            &launch_with_group,
            &crate::process::EnvOverrides::default(),
        );
        assert_eq!(env.get("INSIDE_MACROS").map(String::as_str), Some("1"));
        assert_eq!(env.get("MACROS_TERM_ID").map(String::as_str), Some("42"));
        assert_eq!(
            env.get("MACROS_TAB_GROUP_ID").map(String::as_str),
            Some("7")
        );

        let launch_without_group = TerminalLaunchConfig::default();
        let env = build_terminal_env(
            99,
            "xterm-256color",
            &launch_without_group,
            &crate::process::EnvOverrides::default(),
        );
        assert_eq!(env.get("MACROS_TERM_ID").map(String::as_str), Some("99"));
        assert!(!env.contains_key("MACROS_TAB_GROUP_ID"));
    }

    #[test]
    fn detects_existing_file_line_col_references() {
        let dir = std::env::temp_dir().join(format!("macros-term-ref-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let line = "error at (sample.rs:42:10): boom";
        let cols: Vec<usize> = (0..line.chars().count()).collect();
        // First char ('s' at col 10) must hit; preceding '(' at col 9 and trailing space must not.
        let (target, s, e) = detect_file_ref_at(line, &cols, 10, &dir).expect("first char hit");
        assert_eq!(
            target,
            TermLinkTarget::File {
                path: file.clone(),
                line: Some(42),
                col: Some(10),
            }
        );
        assert_eq!(&line[s..=e], "sample.rs:42:10");
        assert!(detect_file_ref_at(line, &cols, 8, &dir).is_none());

        // Non-existent path returns None.
        let miss = "missing.rs:10:2";
        let mcols: Vec<usize> = (0..miss.chars().count()).collect();
        assert!(detect_file_ref_at(miss, &mcols, 3, &dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_kitty_rgb_rgba_and_png_images() {
        let mk_img =
            |id: u32, format, pixel_width, pixel_height, data: Vec<u8>, revision| KittyImage {
                id,
                image_number: 0,
                format,
                pixel_width,
                pixel_height,
                data: Arc::new(data),
                revision,
                frames: Vec::new(),
                root_gap_ms: 0,
                animation_state: rustty::KittyAnimationState::Stopped,
                current_frame: 0,
                loop_limit: 0,
                loops_completed: 0,
                elapsed_ms: 0,
            };
        let rgb_img = mk_img(
            1,
            KittyImageFormat::Rgb24,
            2,
            1,
            vec![255, 0, 0, 0, 255, 0],
            1,
        );
        let dec = decode_kitty_image(&rgb_img, (0, 0, 0, 0)).expect("rgb decode");
        assert_eq!((dec.pixel_width, dec.pixel_height), (2, 1));

        let rgba_img = mk_img(2, KittyImageFormat::Rgba32, 1, 1, vec![10, 20, 30, 255], 2);
        let dec = decode_kitty_image(&rgba_img, (0, 0, 0, 0)).expect("rgba decode");
        assert_eq!((dec.pixel_width, dec.pixel_height), (1, 1));

        // 2x2 PNG encoded on the fly via the `image` crate (tested uncropped & cropped).
        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let png_img = mk_img(3, KittyImageFormat::Png, 0, 0, png_bytes, 3);
        let dec = decode_kitty_image(&png_img, (0, 0, 0, 0)).expect("png decode");
        assert_eq!((dec.pixel_width, dec.pixel_height), (2, 2));
        let cropped = decode_kitty_image(&png_img, (1, 0, 1, 2)).expect("png crop");
        assert_eq!((cropped.pixel_width, cropped.pixel_height), (1, 2));
    }

    #[test]
    fn parse_file_url_decodes_localhost_and_checks_existence() {
        let dir = std::env::temp_dir().join(format!("macros file url test {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hello world.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let encoded_path = file.to_string_lossy().replace(' ', "%20");
        assert_eq!(
            parse_file_url(&format!("file://localhost{encoded_path}")),
            Some(file.clone())
        );
        assert_eq!(
            parse_file_url(&format!("file://{encoded_path}")),
            Some(file.clone())
        );
        assert_eq!(
            parse_file_url(&format!("file://localhost{encoded_path}.missing")),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_macros_client_editor_command_quotes_paths_with_spaces() {
        assert_eq!(
            format_macros_client_editor_command(Path::new("/usr/local/bin/macros")),
            "/usr/local/bin/macros --client"
        );
        assert_eq!(
            format_macros_client_editor_command(Path::new(
                "/Applications/Macros App.app/Contents/MacOS/macros"
            )),
            "\"/Applications/Macros App.app/Contents/MacOS/macros\" --client"
        );
    }

    #[test]
    fn detect_ssh_file_ref_resolves_relative_and_absolute_paths_with_line_col() {
        let text = "error at src/main.rs:42:7 and /etc/nginx/nginx.conf --flag word";
        let cols: Vec<usize> = (0..text.chars().count()).collect();
        let (target, _, _) =
            detect_ssh_file_ref_at(text, &cols, 12, "prod-box", "/srv/app").expect("rel match");
        assert_eq!(
            target,
            TermLinkTarget::File {
                path: PathBuf::from("/ssh:prod-box:/srv/app/src/main.rs"),
                line: Some(42),
                col: Some(7),
            }
        );

        let (abs_target, _, _) =
            detect_ssh_file_ref_at(text, &cols, 35, "prod-box", "/srv/app").expect("abs match");
        assert_eq!(
            abs_target,
            TermLinkTarget::File {
                path: PathBuf::from("/ssh:prod-box:/etc/nginx/nginx.conf"),
                line: None,
                col: None,
            }
        );

        assert!(detect_ssh_file_ref_at(text, &cols, 54, "prod-box", "/srv/app").is_none());
        assert!(detect_ssh_file_ref_at(text, &cols, 60, "prod-box", "/srv/app").is_none());
    }

    #[test]
    fn is_local_hostname_distinguishes_local_and_remote() {
        assert!(is_local_hostname(""));
        assert!(is_local_hostname("localhost"));
        assert!(is_local_hostname("LOCALHOST"));
        assert!(is_local_hostname("127.0.0.1"));
        assert!(!is_local_hostname("prod-server-99.example.invalid"));
    }
}
