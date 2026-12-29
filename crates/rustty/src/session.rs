//! High-level, thread-safe, non-blocking [`TerminalSession`] binding [`Terminal`] + [`PtyProcess`].
//!
//! - PTY reads and VT parsing run on a background OS thread while UI and scripting consumers read
//!   immutable [`TerminalSnapshot`]s.
//! - All observer callbacks are dispatched strictly **outside** internal locks so handlers can
//!   safely call `snapshot()`, `send_text()`, `resize()`, or `cancel()` without deadlocking.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::base64;
use crate::cell::Hyperlink;
use crate::config::{ClipboardPolicy, ShellCommand, TerminalConfiguration, TerminalTheme};
use crate::event::{PointerShape, ProgressState, ShellEnv, TerminalEvent, TerminalObservation};
use crate::grid::GridRow;
use crate::input::{InputEncoder, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use crate::pty::{PtyCallbacks, PtyError, PtyProcess, PtySize, PtySpawnConfig};
use crate::selection::{GridPoint, SelectionMode, Side, TerminalSelection};
use crate::snapshot::TerminalSnapshot;
use crate::terminal::{Terminal, TerminalCallbacks};
use crate::url_detector::SearchMatch;

type ObserverFn = Arc<dyn Fn(TerminalEvent) + Send + Sync>;

struct Inner {
    terminal: Mutex<Terminal>,
    selection: Mutex<Option<TerminalSelection>>,
    observers: Mutex<HashMap<u64, ObserverFn>>,
    next_observer_id: AtomicU64,
    queued_events: Mutex<Vec<TerminalEvent>>,
    pty: PtyProcess,
    configuration: TerminalConfiguration,
}

impl Inner {
    fn broadcast(&self, event: TerminalEvent) {
        let list: Vec<ObserverFn> = self
            .observers
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        for handler in list {
            handler(event.clone());
        }
    }

    fn with_terminal_locked<R>(&self, f: impl FnOnce(&mut Terminal) -> R) -> R {
        let result = {
            let mut term = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut term)
        };
        let pending = {
            let mut q = self.queued_events.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        };
        for ev in pending {
            self.broadcast(ev);
        }
        result
    }
}

/// Thread-safe, non-blocking terminal session binding [`Terminal`] and [`PtyProcess`].
pub struct TerminalSession {
    inner: Arc<Inner>,
}

impl TerminalSession {
    pub fn new(configuration: TerminalConfiguration) -> Self {
        let inner = Arc::new(Inner {
            terminal: Mutex::new(Terminal::with_configuration(
                configuration.clone(),
                TerminalCallbacks::default(),
            )),
            selection: Mutex::new(None),
            observers: Mutex::new(HashMap::new()),
            next_observer_id: AtomicU64::new(1),
            queued_events: Mutex::new(Vec::new()),
            pty: PtyProcess::new(),
            configuration,
        });

        let weak_resp = Arc::downgrade(&inner);
        let weak_title = Arc::downgrade(&inner);
        let weak_cwd = Arc::downgrade(&inner);
        let weak_cmd = Arc::downgrade(&inner);
        let weak_progress = Arc::downgrade(&inner);
        let weak_bell = Arc::downgrade(&inner);
        let weak_prompt = Arc::downgrade(&inner);
        let weak_clip = Arc::downgrade(&inner);
        let weak_action = Arc::downgrade(&inner);
        let weak_env = Arc::downgrade(&inner);
        let weak_notif = Arc::downgrade(&inner);
        let weak_notif_close = Arc::downgrade(&inner);
        let weak_pointer = Arc::downgrade(&inner);
        let weak_rich_clip = Arc::downgrade(&inner);
        let weak_user_var = Arc::downgrade(&inner);
        let weak_attention = Arc::downgrade(&inner);

        let callbacks = TerminalCallbacks {
            on_response_bytes: Some(Box::new(move |bytes| {
                if let Some(i) = weak_resp.upgrade() {
                    i.pty.write(bytes);
                }
            })),
            on_title_change: Some(Box::new(move |title| {
                if let Some(i) = weak_title.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::TitleChanged(title));
                }
            })),
            on_working_directory_change: Some(Box::new(move |dir| {
                if let Some(i) = weak_cwd.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::WorkingDirectoryChanged(dir));
                }
            })),
            on_command_change: Some(Box::new(move |cmd| {
                if let Some(i) = weak_cmd.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::CommandChanged(cmd));
                }
            })),
            on_progress_change: Some(Box::new(move |state| {
                if let Some(i) = weak_progress.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::ProgressChanged(state));
                }
            })),
            on_bell: Some(Box::new(move || {
                if let Some(i) = weak_bell.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::Bell);
                }
            })),
            on_prompt_event: Some(Box::new(move |mark, absolute_line| {
                if let Some(i) = weak_prompt.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::PromptEvent {
                        mark,
                        absolute_line,
                    });
                }
            })),
            on_clipboard_request: Some(Box::new(move |selection, data| {
                if let Some(i) = weak_clip.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    match data {
                        Some(text) => q.push(TerminalEvent::ClipboardWrite { selection, text }),
                        None => q.push(TerminalEvent::ClipboardQuery { selection }),
                    }
                }
            })),
            on_shell_action: Some(Box::new(move |verb, args| {
                if let Some(i) = weak_action.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::ShellAction { verb, args });
                }
            })),
            on_shell_env_change: Some(Box::new(move |env| {
                if let Some(i) = weak_env.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::ShellEnvChanged(env));
                }
            })),
            on_notification: Some(Box::new(move |notif| {
                if let Some(i) = weak_notif.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::Notification(notif));
                }
            })),
            on_notification_close: Some(Box::new(move |id| {
                if let Some(i) = weak_notif_close.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::NotificationClosed { id });
                }
            })),
            on_pointer_shape_change: Some(Box::new(move |shape| {
                if let Some(i) = weak_pointer.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::PointerShapeChanged(shape));
                }
            })),
            on_rich_clipboard_request: Some(Box::new(move |req| {
                if let Some(i) = weak_rich_clip.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::RichClipboard(req));
                }
            })),
            on_user_var_change: Some(Box::new(move |name, value| {
                if let Some(i) = weak_user_var.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::UserVarChanged { name, value });
                }
            })),
            on_attention_request: Some(Box::new(move |req| {
                if let Some(i) = weak_attention.upgrade()
                    && let Ok(mut q) = i.queued_events.lock()
                {
                    q.push(TerminalEvent::AttentionRequested(req));
                }
            })),
        };

        if let Ok(mut term) = inner.terminal.lock() {
            term.callbacks = callbacks;
        }

        Self { inner }
    }

    pub fn with_size(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        Self::new(TerminalConfiguration {
            cols,
            rows,
            max_scrollback,
            ..TerminalConfiguration::default()
        })
    }

    // --- Event Observation --------------------------------------------------

    /// Registers a multi-subscriber observer for all [`TerminalEvent`]s.
    /// Keep the returned [`TerminalObservation`] alive for as long as you want to receive events.
    pub fn add_observer(
        &self,
        handler: impl Fn(TerminalEvent) + Send + Sync + 'static,
    ) -> TerminalObservation {
        let id = self.inner.next_observer_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut obs) = self.inner.observers.lock() {
            obs.insert(id, Arc::new(handler));
        }
        let weak = Arc::downgrade(&self.inner);
        TerminalObservation::new(move || {
            if let Some(i) = weak.upgrade()
                && let Ok(mut obs) = i.observers.lock()
            {
                obs.remove(&id);
            }
        })
    }

    // --- Process Lifecycle --------------------------------------------------

    /// Starts a shell or process described by [`ShellCommand`] inside the session's PTY.
    pub fn start(
        &self,
        command: &ShellCommand,
        cell_width: u16,
        cell_height: u16,
    ) -> Result<(), PtyError> {
        let (cols, rows) = self.inner.with_terminal_locked(|t| (t.cols(), t.rows()));
        let px_w = cols.saturating_mul(cell_width.max(1) as usize);
        let px_h = rows.saturating_mul(cell_height.max(1) as usize);

        let spawn_cfg = PtySpawnConfig {
            executable: command.executable.clone(),
            arguments: command.arguments.clone(),
            environment: command.environment.clone(),
            working_directory: command.working_directory.clone(),
            size: PtySize::new(cols, rows, px_w, px_h),
            term: self.inner.configuration.term.clone(),
            term_program: self.inner.configuration.term_program.clone(),
            term_program_version: self.inner.configuration.term_program_version.clone(),
        };

        let weak_out = Arc::downgrade(&self.inner);
        let weak_exit = Arc::downgrade(&self.inner);
        let pty_callbacks = PtyCallbacks {
            on_output: Box::new(move |bytes: &[u8]| {
                if let Some(i) = weak_out.upgrade() {
                    let (should_notify, generation) = i.with_terminal_locked(|term| {
                        term.feed(bytes);
                        (!term.modes.synchronized_output, term.generation())
                    });
                    if should_notify {
                        i.broadcast(TerminalEvent::DidUpdate { generation });
                    }
                }
            }),
            on_exit: Box::new(move |exit_code| {
                if let Some(i) = weak_exit.upgrade() {
                    i.broadcast(TerminalEvent::ProcessExited { exit_code });
                }
            }),
        };

        self.inner.pty.start(&spawn_cfg, pty_callbacks)
    }

    pub fn is_running(&self) -> bool {
        self.inner.pty.is_running()
    }

    pub fn child_pid(&self) -> i32 {
        self.inner.pty.child_pid()
    }

    /// Leading argv tokens of the PTY's current foreground process, when
    /// discoverable by the OS (macOS / Linux).
    pub fn foreground_process_args(&self) -> Vec<String> {
        self.inner.pty.foreground_process_args()
    }

    /// Live working directory of the PTY's foreground process or child shell,
    /// when discoverable by the OS (macOS / Linux).
    pub fn child_cwd(&self) -> Option<std::path::PathBuf> {
        self.inner.pty.child_cwd()
    }

    pub fn send_signal(&self, signal: i32) -> bool {
        self.inner.pty.send_signal(signal)
    }

    pub fn terminate(&self) {
        self.inner.pty.terminate();
    }

    // --- State & Configuration Accessors ------------------------------------

    pub fn cols(&self) -> usize {
        self.inner.with_terminal_locked(|t| t.cols())
    }

    pub fn rows(&self) -> usize {
        self.inner.with_terminal_locked(|t| t.rows())
    }

    pub fn title(&self) -> String {
        self.inner.with_terminal_locked(|t| t.title.clone())
    }

    pub fn working_directory(&self) -> Option<String> {
        self.inner
            .with_terminal_locked(|t| t.working_directory.clone())
    }

    pub fn working_directory_host(&self) -> Option<String> {
        self.inner
            .with_terminal_locked(|t| t.working_directory_host.clone())
    }

    pub fn last_command(&self) -> Option<String> {
        self.inner.with_terminal_locked(|t| t.last_command.clone())
    }

    pub fn shell_env(&self) -> ShellEnv {
        self.inner.with_terminal_locked(|t| t.shell_env.clone())
    }

    pub fn prompt_input_column_delta(
        &self,
        viewport_row: usize,
        viewport_col: usize,
    ) -> Option<isize> {
        self.inner
            .with_terminal_locked(|t| t.prompt_input_column_delta(viewport_row, viewport_col))
    }

    pub fn command_text_at_row(&self, abs_line: usize) -> Option<String> {
        self.inner
            .with_terminal_locked(|t| t.command_text_at_row(abs_line))
    }

    pub fn command_start_col_at(&self, abs_line: usize) -> Option<usize> {
        self.inner
            .with_terminal_locked(|t| t.command_start_col_at(abs_line))
    }

    pub fn progress(&self) -> ProgressState {
        self.inner.with_terminal_locked(|t| t.progress)
    }

    /// Current mouse pointer cursor shape requested via Kitty `OSC 22`.
    pub fn pointer_shape(&self) -> PointerShape {
        self.inner.with_terminal_locked(|t| t.pointer_shape())
    }

    /// Expires Mode 2026 Synchronized Output if its watchdog timeout has elapsed, notifying
    /// observers when the display unfreezes.
    pub fn expire_sync_output_if_timed_out(&self) -> bool {
        let unfroze_gen = self.inner.with_terminal_locked(|t| {
            t.expire_sync_output_if_timed_out(std::time::Instant::now())
                .then(|| t.generation())
        });
        if let Some(generation) = unfroze_gen {
            self.inner
                .broadcast(TerminalEvent::DidUpdate { generation });
            true
        } else {
            false
        }
    }

    /// Returns `(output_generation, visible_text_hash)` under a single lock so
    /// callers can tell whether PTY output actually mutated visible text.
    pub fn output_fingerprint(&self) -> (u64, u64) {
        self.inner
            .with_terminal_locked(|t| (t.output_generation(), t.visible_text_hash()))
    }

    pub fn is_alternate_screen(&self) -> bool {
        self.inner
            .with_terminal_locked(|t| t.modes.alternate_screen)
    }

    pub fn theme(&self) -> TerminalTheme {
        self.inner.with_terminal_locked(|t| t.theme().clone())
    }

    pub fn set_theme(&self, theme: TerminalTheme) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.set_theme(theme);
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn clipboard_policy(&self) -> ClipboardPolicy {
        self.inner.with_terminal_locked(|t| t.clipboard_policy)
    }

    pub fn set_clipboard_policy(&self, policy: ClipboardPolicy) {
        self.inner
            .with_terminal_locked(|t| t.clipboard_policy = policy);
    }

    pub fn set_cursor_shape(&self, shape: crate::grid::CursorShape) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.primary_screen.cursor.shape = shape;
            t.alternate_screen.cursor.shape = shape;
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    // --- Stream Feeding, Snapshots, Scrollback & Resizing -------------------

    /// Feeds raw bytes directly into the VT emulator (useful for synthetic/offline testing).
    pub fn feed(&self, bytes: &[u8]) {
        let (should_notify, generation) = self.inner.with_terminal_locked(|term| {
            term.feed(bytes);
            (!term.modes.synchronized_output, term.generation())
        });
        if should_notify {
            self.inner
                .broadcast(TerminalEvent::DidUpdate { generation });
        }
    }

    pub fn feed_str(&self, s: &str) {
        self.feed(s.as_bytes());
    }

    /// Returns an immutable [`TerminalSnapshot`] for lock-free UI rendering or scripting.
    pub fn snapshot(&self) -> TerminalSnapshot {
        self.inner.with_terminal_locked(|t| t.snapshot(true))
    }

    /// Captures an immutable [`TerminalSnapshot`] and atomically clears dirty-row damage flags.
    pub fn take_snapshot(&self) -> TerminalSnapshot {
        self.inner.with_terminal_locked(|t| t.take_snapshot(true))
    }

    /// Current monotonic state generation (increments on PTY output, scroll, resize, or theme change).
    pub fn generation(&self) -> u64 {
        self.inner.with_terminal_locked(|t| t.generation())
    }

    pub fn snapshot_at_offset(&self, display_offset: usize) -> TerminalSnapshot {
        self.inner
            .with_terminal_locked(|t| t.snapshot_at_offset(display_offset))
    }

    pub fn input_modes(
        &self,
    ) -> (
        crate::modes::TerminalModes,
        crate::input::KittyKeyboardFlags,
    ) {
        self.inner
            .with_terminal_locked(|t| (t.modes, t.active_kitty_keyboard()))
    }

    /// Runs a read-only closure directly against the locked [`Terminal`] and current selection.
    pub fn with_terminal<R>(
        &self,
        f: impl FnOnce(&Terminal, Option<&TerminalSelection>) -> R,
    ) -> R {
        let term = self
            .inner
            .terminal
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sel = self
            .inner
            .selection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f(&term, sel.as_ref())
    }

    /// Runs a mutable closure against the locked [`Terminal`] and current selection (used by
    /// incremental renderers that consume dirty-row damage flags atomically with snapshot capture).
    pub fn with_terminal_mut<R>(
        &self,
        f: impl FnOnce(&mut Terminal, Option<&TerminalSelection>) -> R,
    ) -> R {
        let mut term = self
            .inner
            .terminal
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sel = self
            .inner
            .selection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f(&mut term, sel.as_ref())
    }

    /// Returns the viewport row indices marked dirty since the last call and resets damage flags.
    pub fn take_dirty_rows(&self) -> Vec<usize> {
        self.inner.with_terminal_locked(|t| t.take_dirty_rows())
    }

    /// Clears all dirty-row damage flags on the active screen.
    pub fn clear_dirty_rows(&self) {
        self.inner.with_terminal_locked(|t| t.clear_dirty_rows());
    }

    pub fn row_at_absolute_line(&self, line: usize) -> Option<GridRow> {
        self.inner.with_terminal_locked(|t| {
            t.active_screen()
                .row_at_absolute_line(line)
                .map(|r| r.to_grid_row())
        })
    }

    pub fn total_lines(&self) -> usize {
        self.inner
            .with_terminal_locked(|t| t.active_screen().total_lines())
    }

    pub fn scroll(&self, delta: i32) {
        if delta == 0 {
            return;
        }
        let generation = self.inner.with_terminal_locked(|t| {
            t.scroll_display(delta);
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn scroll_to_bottom(&self) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.scroll_to_bottom();
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn display_offset(&self) -> usize {
        self.inner.with_terminal_locked(|t| t.display_offset())
    }

    pub fn set_display_offset(&self, offset: usize) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.set_display_offset(offset);
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn scroll_to_absolute_line(&self, abs_line: usize) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.scroll_to_absolute_line(abs_line);
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn resize(&self, cols: usize, rows: usize, pixel_width: usize, pixel_height: usize) {
        let (c, r, generation) = self.inner.with_terminal_locked(|term| {
            term.resize(cols, rows, pixel_width, pixel_height);
            (term.cols(), term.rows(), term.generation())
        });
        self.inner
            .pty
            .resize(PtySize::new(c, r, pixel_width, pixel_height));
        self.inner
            .broadcast(TerminalEvent::Resized { cols: c, rows: r });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn clear_scrollback(&self) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.clear_scrollback();
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    pub fn reset(&self) {
        let generation = self.inner.with_terminal_locked(|t| {
            t.hard_reset();
            t.generation()
        });
        self.inner
            .broadcast(TerminalEvent::DidUpdate { generation });
    }

    // --- Input Forwarding ---------------------------------------------------

    pub fn send_bytes(&self, bytes: Vec<u8>) {
        self.inner.pty.write(bytes);
    }

    pub fn encode_key(&self, event: &KeyEvent) -> Vec<u8> {
        let (modes, kitty) = self
            .inner
            .with_terminal_locked(|t| (t.modes, t.active_kitty_keyboard()));
        InputEncoder::encode_key(event, &modes, kitty)
    }

    pub fn send_key(&self, event: &KeyEvent) {
        let bytes = self.encode_key(event);
        if !bytes.is_empty() {
            self.inner.pty.write(bytes);
        }
    }

    pub fn send_text(&self, text: &str) {
        self.inner.pty.write(text.as_bytes().to_vec());
    }

    pub fn send_command(&self, command: &str) {
        let mut bytes = command.as_bytes().to_vec();
        bytes.push(b'\r');
        self.inner.pty.write(bytes);
    }

    pub fn send_return(&self) {
        self.inner.pty.write(vec![b'\r']);
    }

    pub fn send_interrupt(&self) {
        self.inner.pty.write(vec![0x03]);
    }

    pub fn send_eof(&self) {
        self.inner.pty.write(vec![0x04]);
    }

    pub fn send_paste(&self, text: &str) {
        let modes = self.inner.with_terminal_locked(|t| t.modes);
        self.inner
            .pty
            .write(InputEncoder::encode_paste(text, &modes));
    }

    pub fn send_mouse(
        &self,
        button: MouseButton,
        kind: MouseEventKind,
        col: usize,
        row: usize,
        modifiers: KeyModifiers,
    ) {
        let (modes, cell_px) = self
            .inner
            .with_terminal_locked(|t| (t.modes, t.cell_pixel_size()));
        let (px_x, px_y) = if modes.sgr_pixel_mouse {
            (
                Some(col.saturating_mul(cell_px.0).saturating_add(cell_px.0 / 2)),
                Some(row.saturating_mul(cell_px.1).saturating_add(cell_px.1 / 2)),
            )
        } else {
            (None, None)
        };
        let bytes = InputEncoder::encode_mouse_with_pixels(
            button, kind, col, row, px_x, px_y, modifiers, &modes,
        );
        if !bytes.is_empty() {
            self.inner.pty.write(bytes);
        }
    }

    /// Sends a mouse event with exact 0-based viewport pixel coordinates `(pixel_x, pixel_y)`
    /// (used when Mode 1016 `sgr_pixel_mouse` is active).
    #[allow(clippy::too_many_arguments)]
    pub fn send_mouse_pixels(
        &self,
        button: MouseButton,
        kind: MouseEventKind,
        col: usize,
        row: usize,
        pixel_x: usize,
        pixel_y: usize,
        modifiers: KeyModifiers,
    ) {
        let modes = self.inner.with_terminal_locked(|t| t.modes);
        let bytes = InputEncoder::encode_mouse_with_pixels(
            button,
            kind,
            col,
            row,
            Some(pixel_x),
            Some(pixel_y),
            modifiers,
            &modes,
        );
        if !bytes.is_empty() {
            self.inner.pty.write(bytes);
        }
    }

    /// Translates wheel scrolling into Up/Down arrow keys on the alternate screen when Mode 1007
    /// (`alternate_scroll`) is enabled and mouse tracking is off. Returns `true` if handled.
    pub fn send_alternate_scroll(&self, lines: i32) -> bool {
        let modes = self.inner.with_terminal_locked(|t| t.modes);
        let bytes = InputEncoder::encode_alternate_scroll(lines, &modes);
        if bytes.is_empty() {
            return false;
        }
        self.inner.pty.write(bytes);
        true
    }

    /// Updates the terminal's dark/light appearance and emits a Mode 2031 (`CSI ? 997 ; 1/2 n`)
    /// notification to the PTY when the running application subscribed to color scheme updates.
    pub fn notify_color_scheme(&self, is_dark: bool) {
        self.inner
            .with_terminal_locked(|t| t.set_color_scheme(is_dark));
    }

    pub fn send_focus(&self, focused: bool) {
        let modes = self.inner.with_terminal_locked(|t| t.modes);
        let bytes = InputEncoder::encode_focus(focused, &modes);
        if !bytes.is_empty() {
            self.inner.pty.write(bytes);
        }
    }

    pub fn respond_to_clipboard_query(&self, selection: &str, text: &str) {
        let encoded = base64::encode(text.as_bytes());
        self.inner
            .pty
            .write(format!("\x1b]52;{selection};{encoded}\x1b\\").into_bytes());
    }

    /// Streams an `OSC 5522` rich MIME clipboard read response back to the PTY.
    pub fn respond_to_rich_clipboard_read(&self, id: Option<&str>, mime: &str, data: &[u8]) {
        let id_part = id.map_or(String::new(), |v| format!(":id={v}"));
        let mime_b64 = base64::encode(mime.as_bytes());
        let mut out = format!("\x1b]5522;type=read:status=OK{id_part}\x1b\\");
        for chunk in data.chunks(4096) {
            let b64 = base64::encode(chunk);
            out.push_str(&format!(
                "\x1b]5522;type=read:status=DATA:mime={mime_b64}{id_part};{b64}\x1b\\"
            ));
        }
        out.push_str(&format!("\x1b]5522;type=read:status=DONE{id_part}\x1b\\"));
        self.inner.pty.write(out.into_bytes());
    }

    /// Reports that the user clicked/activated an `OSC 99` notification.
    pub fn report_notification_activated(&self, id: &str, button_index: Option<usize>) {
        self.inner
            .with_terminal_locked(|t| t.report_notification_activated(id, button_index));
    }

    /// Reports that an `OSC 99` notification was closed/dismissed.
    pub fn report_notification_closed(&self, id: &str) {
        self.inner
            .with_terminal_locked(|t| t.report_notification_closed(id));
    }

    /// Advances active Kitty graphics animations by `delta_ms` milliseconds, notifying observers
    /// if any frame stepped.
    pub fn tick_animations(&self, delta_ms: u64) -> bool {
        let changed_gen = self
            .inner
            .with_terminal_locked(|t| t.tick_animations(delta_ms).then(|| t.generation()));
        if let Some(generation) = changed_gen {
            self.inner
                .broadcast(TerminalEvent::DidUpdate { generation });
            true
        } else {
            false
        }
    }

    /// Returns the delay in milliseconds until the next active Kitty animation frame, if any.
    pub fn next_animation_delay_ms(&self) -> Option<u64> {
        self.inner
            .with_terminal_locked(|t| t.next_animation_delay_ms())
    }

    // --- Selection Helpers --------------------------------------------------

    /// Starts a pointer selection at viewport cell `(row, col, side)`.
    pub fn selection_start(&self, row: usize, col: usize, side: Side) {
        let point = self.viewport_to_grid_point(row, col);
        if let Ok(mut sel) = self.inner.selection.lock() {
            *sel = Some(TerminalSelection::start_at(
                point,
                side,
                SelectionMode::Character,
            ));
        }
    }

    /// Extends the active pointer selection to viewport cell `(row, col, side)`.
    pub fn selection_update(&self, row: usize, col: usize, side: Side) {
        let point = self.viewport_to_grid_point(row, col);
        if let Ok(mut sel) = self.inner.selection.lock()
            && let Some(active) = sel.as_mut()
        {
            active.update(point, side);
        }
    }

    pub fn selection_clear(&self) {
        if let Ok(mut sel) = self.inner.selection.lock() {
            *sel = None;
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        let sel = self.inner.selection.lock().ok().and_then(|g| *g)?;
        let text = self.extract_selection(&sel);
        (!text.is_empty()).then_some(text)
    }

    fn viewport_to_grid_point(&self, row: usize, col: usize) -> GridPoint {
        self.inner.with_terminal_locked(|t| {
            let scr = t.active_screen();
            let base = scr.scrollback.len().saturating_sub(t.display_offset());
            let abs_line = (base + row).min(scr.total_lines().saturating_sub(1));
            let clamped_col = col.min(scr.cols().saturating_sub(1));
            GridPoint::new(abs_line, clamped_col)
        })
    }

    // --- Text, Search, Selection, Hyperlinks & Shell Integration ------------

    pub fn visible_text(&self) -> String {
        self.inner.with_terminal_locked(|t| t.visible_text())
    }

    pub fn full_text(&self) -> String {
        self.inner.with_terminal_locked(|t| t.full_text())
    }

    pub fn text_in_line_range(&self, range: std::ops::Range<usize>) -> String {
        self.inner
            .with_terminal_locked(|t| t.text_in_line_range(range))
    }

    pub fn search(&self, query: &str, case_sensitive: bool) -> Vec<GridPoint> {
        self.inner
            .with_terminal_locked(|t| t.search(query, case_sensitive))
    }

    pub fn search_matches(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        self.inner
            .with_terminal_locked(|t| t.search_matches(query, case_sensitive))
    }

    pub fn search_regex(
        &self,
        pattern: &str,
        case_sensitive: bool,
    ) -> Result<Vec<SearchMatch>, String> {
        self.inner
            .with_terminal_locked(|t| t.search_regex(pattern, case_sensitive))
    }

    pub fn extract_selection(&self, selection: &TerminalSelection) -> String {
        self.inner
            .with_terminal_locked(|t| selection.extract_text(t.active_screen(), &t.graphemes))
    }

    pub fn word_selection(&self, point: GridPoint) -> TerminalSelection {
        self.inner.with_terminal_locked(|t| {
            TerminalSelection::word_selection(point, t.active_screen(), &t.graphemes)
        })
    }

    pub fn hyperlink_at(&self, point: GridPoint) -> Option<Hyperlink> {
        self.inner
            .with_terminal_locked(|t| t.hyperlink_at(point).cloned())
    }

    pub fn url_at(&self, point: GridPoint) -> Option<(String, usize, usize)> {
        self.inner.with_terminal_locked(|t| t.url_at(point))
    }

    pub fn prompt_line_indices(&self) -> Vec<usize> {
        self.inner.with_terminal_locked(|t| t.prompt_line_indices())
    }

    pub fn next_prompt_line(&self, after: usize) -> Option<usize> {
        self.prompt_line_indices()
            .into_iter()
            .find(|&line| line > after)
    }

    pub fn previous_prompt_line(&self, before: usize) -> Option<usize> {
        self.prompt_line_indices()
            .into_iter()
            .rfind(|&line| line < before)
    }

    pub fn last_exit_code(&self) -> Option<i32> {
        self.inner.with_terminal_locked(|t| t.last_exit_code())
    }

    pub fn last_command_output(&self) -> Option<String> {
        self.inner.with_terminal_locked(|t| t.last_command_output())
    }

    pub fn row_plain_text_with_cols(&self, abs_line: usize) -> Option<(String, Vec<usize>)> {
        self.inner.with_terminal_locked(|t| {
            let row = t.active_screen().row_at_absolute_line(abs_line)?;
            Some(row.plain_text_with_cols(&t.graphemes))
        })
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.inner.pty.terminate();
    }
}
