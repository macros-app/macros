use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use ropey::Rope;

use super::EditorCommand;

/// Lock `m`, recovering the inner value if a caught panic poisoned it so
/// `catch_unwind` crash isolation on the engine thread cannot cascade into a
/// permanent panic on the UI or engine thread.
pub(crate) fn lock_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct QueueInner {
    cmds: Vec<EditorCommand>,
    minor: MinorOverlay,
}

/// The engine thread's outbox: the [`EditorCommand`]s Scheme queued during the
/// current job, handed to the editor (in order) when the job finishes.
#[derive(Clone, Default)]
pub(crate) struct Queue(Arc<Mutex<QueueInner>>);

impl Queue {
    /// Queue one command.
    pub(crate) fn push(&self, cmd: EditorCommand) {
        let mut inner = lock_recover(&self.0);
        inner.minor.note(&cmd);
        inner.cmds.push(cmd);
    }

    /// Queue several commands under one lock (a batch primitive's output).
    pub(crate) fn extend(&self, cmds: impl IntoIterator<Item = EditorCommand>) {
        let mut inner = lock_recover(&self.0);
        for cmd in cmds {
            inner.minor.note(&cmd);
            inner.cmds.push(cmd);
        }
    }

    /// Take everything queued so far, oldest first.
    pub(crate) fn drain(&self) -> Vec<EditorCommand> {
        std::mem::take(&mut lock_recover(&self.0).cmds)
    }

    /// The snapshot's space-joined minor modes with the toggles queued since
    /// it was published applied on top (see [`MinorOverlay`]).
    pub(crate) fn minor_modes(&self, snapshot: &str) -> String {
        lock_recover(&self.0).minor.apply(snapshot)
    }

    /// Forget the recorded toggles — at the start of each engine job, so a
    /// job never sees another's (the editor has applied or will apply them,
    /// and the snapshot it publishes then carries them).
    pub(crate) fn reset_minor_overlay(&self) {
        lock_recover(&self.0).minor = MinorOverlay::default();
    }
}

/// Minor-mode toggles the current engine job has queued, so
/// `(active-minor-modes)` sees a mode the same script already enabled or
/// disabled (`(my-mode) (my-mode)` flips twice, not once). Reset at the start
/// of every engine job, so entries never outlive the script that queued them.
///
/// The snapshot describes the buffer the script started in; once the script
/// queues a command that may select another buffer, later toggles target that
/// buffer, so they are not recorded (the reads still describe the first one).
#[derive(Default)]
struct MinorOverlay {
    /// Mode name → on (`true`) / off, last write wins.
    toggles: Vec<(String, bool)>,
    /// A buffer- or window-selecting command was queued.
    switched: bool,
}

impl MinorOverlay {
    fn note(&mut self, cmd: &EditorCommand) {
        use EditorCommand::*;
        let (name, on) = match cmd {
            EnableMinorMode(name) => (name, true),
            DisableMinorMode(name) => (name, false),
            _ => {
                self.switched |= cmd.may_select_buffer();
                return;
            }
        };
        if self.switched {
            return;
        }
        self.toggles.retain(|(n, _)| n != name);
        self.toggles.push((name.clone(), on));
    }

    fn apply(&self, snapshot: &str) -> String {
        let mut modes: Vec<&str> = snapshot.split_whitespace().collect();
        for (name, on) in &self.toggles {
            modes.retain(|m| m != name);
            if *on {
                modes.push(name);
            }
        }
        modes.join(" ")
    }
}

pub(crate) type BufferNames = Arc<Mutex<Vec<String>>>;
/// Buffer name → absolute file path, for buffers visiting a file. Lets Scheme
/// resolve a non-active buffer's path (`buffer-file-name-of`) — the snapshot
/// bridges only expose the active buffer. Published alongside `BufferNames`.
pub(crate) type BufferPaths = Arc<Mutex<HashMap<String, String>>>;
/// Major mode name → its derivation parent (`None` for a root mode), the
/// engine-side copy of the editor's [`crate::mode::ModeRegistry`] edges.
/// `register-mode` writes it synchronously as it queues the registration, so
/// `(mode-parent name)` sees a mode the moment it is defined — before the
/// queued command reaches the editor.
pub(crate) type ModeParents = Arc<Mutex<HashMap<String, Option<String>>>>;
/// A snapshot of the active buffer, published by the editor before it dispatches
/// a command so the read bridges (`buffer-string`, `point`, `region-text`, …)
/// see the buffer as of the moment the command was invoked — Emacs's command
/// semantics. The text is held as a [`Rope`] handle, so publishing is an O(1)
/// copy-on-write clone rather than a full-buffer copy, and still gives Scheme
/// the full read surface Emacs Lisp expects.
#[derive(Default, Clone)]
pub struct EditorSnapshot {
    /// Active buffer name.
    pub name: String,
    /// Point's line (0-based).
    pub line: usize,
    /// Buffer's directory — visited file's parent, else the process cwd
    /// (Emacs's buffer-local `default-directory`).
    pub directory: String,
    /// Active tab group's local directory — the active buffer's live terminal
    /// CWD or visited file parent, else the tab group's lead pane directory
    /// (matching the title-bar tab group), or `""` when no pane in the active
    /// tab group has a local directory.
    pub tab_group_directory: String,
    /// Whether `tab_group_directory` came from a live embedded terminal's CWD
    /// (exact directory should be preserved) rather than a file's parent
    /// directory (which should resolve to its enclosing project root when one
    /// exists).
    pub tab_group_directory_is_terminal: bool,
    /// The visited file's full path, or "" for a buffer with no file (Emacs's
    /// `buffer-file-name`). Lets Scheme reveal the current file in dired etc.
    pub path: String,
    /// Point as a byte offset.
    pub point: usize,
    /// The full buffer text. A [`Rope`] handle, not an owned `String`: the editor
    /// publishes it with an O(1) copy-on-write clone (no per-command full-text
    /// copy), and the read bridges materialize only the slice they need from
    /// the lock-free `ArcSwap` snapshot.
    pub text: Rope,
    /// The published buffer's edit tick (see `Buffer::tick`): captured by
    /// `(guard-buffer-unchanged …)` so a decoration batch computed from this
    /// snapshot can be dropped if the buffer was edited before it applied.
    pub tick: u64,
    /// The accessible byte range while the buffer is narrowed (`C-x n n`),
    /// for `point-min` / `point-max` and the searches; `None` when widened.
    pub narrow: Option<(usize, usize)>,
    /// Whether the active buffer is read-only (`C-x C-q` or a special buffer),
    /// for `(buffer-read-only?)`.
    pub read_only: bool,
    /// Active minor-mode names, space-joined ("" when none) — the stack
    /// entries above the major plus any `:global` modes that are on. Scheme
    /// tests membership via
    /// `(active-minor-modes)`.
    pub minor_modes: String,
    /// The active buffer's mode names, bottom-up, space-joined
    /// ("fundamental rust my-minor" — topmost last), for `(mode-stack)`.
    pub mode_stack: String,
    /// The active region's byte range, if the mark is active.
    pub region: Option<(usize, usize)>,
    /// Every selection as an `(anchor, head)` pair — primary first, then any
    /// secondary (multiple-cursor / Helix) selections. For `(selections)`, which
    /// scheme/helix.scm reads to move and edit each selection independently.
    pub selections: Vec<(usize, usize)>,
    /// Text properties `(start, end, key, value)`, for `get-text-property`.
    pub props: Vec<(usize, usize, String, String)>,
    /// Buffer-local variables `(key, value)`, for `buffer-local-get`.
    pub locals: Vec<(String, String)>,
    /// Registered hooks as `(hook-name, [function-name …])` in registration
    /// order — for `(hook-names)` and `(hook-registered-functions hook)`
    /// (`describe-variable` renders a hook's live registrations).
    pub hooks: Vec<(String, Vec<String>)>,
    /// Active-buffer LSP diagnostics, one record each as
    /// `"line\tcol\tseverity\tmessage"` (line/col 0-based), for `(diagnostics)`.
    pub diagnostics: Vec<String>,
    /// Pane (window) ids in cycle order, for `(window-list)`.
    pub windows: Vec<usize>,
    /// Each pane's `(id, buffer-name)`, for `(get-buffer-window name)` — lets
    /// Scheme find which window (if any) is already showing a buffer.
    pub window_buffers: Vec<(usize, String)>,
    /// The selected pane (window) id, for `(selected-window)`.
    pub selected_window: usize,
    /// The zoomed pane (window) id in the active tab group, if zoom is active,
    /// for `(window-zoomed?)` and `(zoomed-window)`.
    pub zoomed_window: Option<usize>,
    /// Whether the active buffer has a ready, opened LSP server, for
    /// `(lsp-server-ready?)` — lets Scheme guard LSP calls.
    pub lsp_ready: bool,
    /// Approximate first/last buffer line currently on screen, for `(visible-lines)`
    /// — avy scopes its jump hints to what the user can see.
    pub visible_lines: (usize, usize),
    /// Selected pane's visible text-area width in monospace character columns
    /// (`0` before the first frame lays out), for `(window-columns)`.
    pub viewport_cols: usize,
    /// Selected pane's visible text-area height in lines (`0` before the first
    /// frame lays out), for `(window-rows)`.
    pub viewport_rows: usize,
    /// The cursor's row within the viewport (display rows, folds collapsed), for
    /// `(window-cursor-row)` — magit captures it before a refresh and restores it
    /// after so the buffer doesn't visually jump.
    pub cursor_screen_row: usize,
    /// Whether evil (modal) editing is currently active — true in any evil state
    /// (Normal/Insert/Visual/…), false when disabled. For `(evil-enabled?)`, so
    /// Scheme can branch on the active keybinding style (e.g. open the vim or the
    /// emacs tutorial to match what the user is using).
    pub evil_enabled: bool,
    /// Whether Helix (selection-first) modal editing is active. Distinct from
    /// `evil_enabled`, which is also true under Helix (the Normal/Insert state
    /// machine is shared) — `(helix-enabled?)` lets Scheme branch on the style,
    /// e.g. open the Helix tutorial instead of the Vim one.
    pub helix_enabled: bool,
    /// Whether a keyboard macro is being recorded right now. For
    /// `(kbd-macro-recording?)`: evil's `q` toggle must read the editor's real
    /// state, not a Scheme-side mirror that desyncs the moment the user reaches
    /// for the Emacs chords (`C-x (` / `C-x )`) instead.
    pub kbd_macro_recording: bool,
    /// The Vim/Helix count typed before a count-aware command (`3` in `3dd`),
    /// or 0 when none was typed. For `(prefix-count)`; see `set-count-aware!`.
    pub prefix_count: usize,
    /// A pending universal argument (`C-u` → 4, `C-u 7` → 7) when the
    /// command was invoked, for `(current-prefix-arg)`; `None` without one.
    pub prefix_arg: Option<i64>,
    /// Whether `rectangle-mark-mode` (`C-x SPC`) is on, for
    /// `(rectangle-mark-mode?)`.
    pub rect_mark: bool,
    /// The modal state name ("normal", "insert", "visual", "visual-line",
    /// "visual-block"; "" when modal editing is off), for `(evil-state)`.
    pub evil_state: String,
    /// The active `/` search regex ("" when none) and its direction, for
    /// `(search-query)` / `(search-forward?)` — the `n`/`N` motions.
    pub search_query: String,
    pub search_forward: bool,
    /// The buffer's major mode (top of its mode stack), for `(major-mode)`.
    pub major_mode: String,
    /// The buffer's Vim marks `(name, byte)`, for `(mark-position "a")`.
    pub marks: Vec<(String, usize)>,
    /// The buffer's highlighting language ("rust", "python", …; "" when none),
    /// for `(buffer-language)`.
    pub language: String,
    /// The buffer's current syntax tree (a refcounted copy), for the
    /// synchronous `ts-*` reads behind tree-sitter text objects and motions.
    pub tree: Option<highlights::Tree>,
    /// The active grid buffer's state, for the `grid-*` reads; `None` when
    /// the active buffer isn't a grid.
    pub grid: Option<GridSnapshot>,
    /// The active hex buffer's state, for the `hex-*` reads; `None` when the
    /// active buffer isn't a hex buffer.
    pub hex: Option<HexSnapshot>,
    /// The active prose buffer's state, for the `prose-*` reads; `None` when
    /// the active buffer isn't a prose buffer.
    pub prose: Option<ProseSnapshot>,
    /// Active terminal's reported project/toolchain environment label (e.g. `"venv:.venv"`),
    /// for `(terminal-shell-env)`.
    pub terminal_shell_env: String,
    /// Active terminal's allowlisted shell environment variables (`VIRTUAL_ENV`, etc.),
    /// for `(terminal-env-var name)`.
    pub terminal_env_vars: Vec<(String, String)>,
}

/// What Scheme can read about the active hex buffer.
#[derive(Default, Clone)]
pub struct HexSnapshot {
    /// The byte offset of point.
    pub offset: usize,
    /// The buffer's length in bytes.
    pub size: usize,
    /// The selected range `(start end)`, end exclusive, when one is active.
    pub selection: Option<(usize, usize)>,
    /// The byte at point (`None` at the append slot after the last byte).
    pub byte: Option<u8>,
}

/// What Scheme can read about the active prose buffer.
#[derive(Default, Clone)]
pub struct ProseSnapshot {
    pub words: usize,
    pub chars: usize,
    pub sentences: usize,
    pub paragraphs: usize,
    pub reading_minutes: usize,
    pub word_goal: usize,
    pub focus: String,
    pub lens: String,
    pub typewriter: bool,
    pub outline: bool,
    pub margin_notes: bool,
    pub toolbar: bool,
    pub book_indent: bool,
    pub font_size: f32,
    pub column_width: f32,
    /// `(level, title, start_offset, section_words)` for every heading.
    pub headings: Vec<(u8, String, usize, usize)>,
}

/// What Scheme can read about the active grid without a round trip: small,
/// bounded values only (cell *data* in bulk goes through `grid-read-range`).
#[derive(Default, Clone)]
pub struct GridSnapshot {
    pub cursor: (usize, usize),
    /// Selected rectangle `(r0, c0, r1, c1)`, inclusive; the cursor cell
    /// alone when nothing is selected.
    pub selection: (usize, usize, usize, usize),
    pub rows: usize,
    pub cols: usize,
    /// The cursor cell's value (the text being typed while editing).
    pub value: String,
    pub header: bool,
    /// Row 1's values when it is a header, else empty.
    pub header_names: Vec<String>,
    /// Inferred type per used column: "int", "float", "bool", "date", "text".
    pub col_types: Vec<String>,
    pub frozen_rows: usize,
    pub frozen_cols: usize,
    /// Zoom in percent.
    pub zoom: f64,
    pub editing: bool,
    /// The cursor cell's formula (`=SUM(A1:A3)`), if it holds one.
    pub formula: Option<String>,
    /// Every cell, for the synchronous `grid-cell` / `grid-column-values`
    /// reads; `None` when the grid is too large to copy per change (those
    /// reads then report an error and `grid-read-range` remains).
    pub cells: Option<Arc<sheets::grid::model::CellsSnapshot>>,
    /// The active row filter, for `(grid-row-visible? r)`.
    pub filter: Option<Arc<sheets::grid::view::Only>>,
    /// Rows shown (all rows when unfiltered).
    pub visible_rows: usize,
    /// An `.xlsx`'s sheet names (empty for CSV), and the one shown.
    pub sheets: Vec<String>,
    pub sheet: Option<String>,
}

/// The published editor snapshot. An [`ArcSwap`] rather than a `Mutex`: the
/// editor publishes a new snapshot with a single atomic store and the Scheme
/// read bridges `load()` it without ever taking a lock, so a read bridge and a
/// publish never block each other (and neither blocks the UI thread).
pub(crate) type SharedSnapshot = Arc<ArcSwap<EditorSnapshot>>;

/// Markers: byte positions that move as the buffer is edited (Emacs markers).
/// Shared so `make-marker` can allocate an id and return it synchronously from
/// the engine thread, while the editor adjusts positions on every edit.
#[derive(Default)]
pub(crate) struct MarkerStore {
    pub(crate) next: u64,
    pub(crate) positions: HashMap<u64, usize>,
    /// Buffer-bound markers (`make-buffer-marker`): id → the buffer they
    /// belong to. Unlike plain markers these survive a buffer switch.
    pub(crate) owners: HashMap<u64, String>,
    /// Buffer-bound markers whose buffer is not the active one, frozen at
    /// their last position until it is again (see [`Self::switch`]).
    pub(crate) parked: HashMap<u64, usize>,
}

impl MarkerStore {
    /// Allocate a fresh id for a marker at `pos` — the single id source shared
    /// by the Rust-side [`ScriptEngine::add_marker`] and Scheme's
    /// `(make-marker pos)`, so the two sides can never hand out colliding ids
    /// (ids start at 1).
    pub(crate) fn alloc(&mut self, pos: usize) -> u64 {
        self.next += 1;
        let id = self.next;
        self.positions.insert(id, pos);
        id
    }

    /// A marker's position, live or parked.
    pub(crate) fn position(&self, id: u64) -> Option<usize> {
        self.positions
            .get(&id)
            .or_else(|| self.parked.get(&id))
            .copied()
    }

    /// The active buffer changed from `left` to `entered`. Plain markers are
    /// positions in `left` and are dropped; buffer-bound ones of `left` park,
    /// and those of `entered` resume tracking edits.
    pub(crate) fn switch(&mut self, left: &str, entered: &str) {
        for (id, pos) in std::mem::take(&mut self.positions) {
            if self.owners.get(&id).is_some_and(|b| b == left) {
                self.parked.insert(id, pos);
            }
        }
        let owners = &self.owners;
        let back: Vec<u64> = (self.parked.keys().copied())
            .filter(|id| owners.get(id).is_some_and(|b| b == entered))
            .collect();
        for id in back {
            if let Some(pos) = self.parked.remove(&id) {
                self.positions.insert(id, pos);
            }
        }
    }

    /// Forget marker `id` entirely.
    pub(crate) fn remove(&mut self, id: u64) {
        self.positions.remove(&id);
        self.parked.remove(&id);
        self.owners.remove(&id);
    }
}
pub(crate) type Markers = Arc<Mutex<MarkerStore>>;

/// The applied editor options, published by the editor after every option change
/// so Scheme can read them back via `(get-option "name")`.
pub(crate) type Options = Arc<Mutex<HashMap<String, crate::settings::OptionValue>>>;

/// A monotonic id source shared among the `make-process` / `make-terminal`
/// bridges on the engine thread. Each lives in its own editor-side map keyed by
/// id, so they don't need to share the marker counter (which is for markers
/// only) — a dedicated atomic keeps the concern separate.
#[derive(Clone, Default)]
pub(crate) struct IdGen(Arc<std::sync::atomic::AtomicU64>);
impl IdGen {
    pub(crate) fn next(&self) -> u64 {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }
}

/// One restorable local terminal buffer in [`SessionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTerminal {
    /// Buffer name at save time (used to link layout leaves back to this
    /// terminal instance, and preserved verbatim when `auto_rename` is `false`).
    pub name: String,
    /// Working directory to reopen the terminal in (empty if unknown).
    pub cwd: String,
    /// Whether the terminal uses dynamic auto-naming (`true`) or an explicit
    /// user/caller name (`false`).
    pub auto_rename: bool,
}

/// Editor state that session persistence (scheme/session.scm's savehist +
/// desktop) reads: the history rings and the window/buffer layout. Unlike the
/// per-command [`EditorSnapshot`] it is published ON DEMAND — by
/// `(session-refresh callback)` just before the callback runs, and right before
/// `kill-emacs-hook` — so the hot command path never clones the kill ring.
#[derive(Default, Clone)]
pub struct SessionState {
    /// Shared minibuffer input history, oldest first.
    pub minibuffer_history: Vec<String>,
    /// Kill ring, oldest first.
    pub kill_ring: Vec<String>,
    /// Completed search strings (isearch + evil `/` `?`), oldest first.
    pub search_ring: Vec<String>,
    /// Commands run via `M-x` (minibuffer or Helm), oldest first.
    pub command_history: Vec<String>,
    /// File-visiting buffers as `(path, point)`, in buffer-ring order with the
    /// active buffer last.
    pub file_buffers: Vec<(String, usize)>,
    /// Local terminal buffers in buffer-ring order with the active terminal last.
    pub terminal_buffers: Vec<SessionTerminal>,
    /// The window split tree, or `None` before the first publish.
    pub layout: Option<super::LayoutSpec>,
    /// All workspace tab groups as `(active?, layout)` in title-bar order.
    pub tab_group_layouts: Vec<(bool, super::LayoutSpec)>,
}

/// The published [`SessionState`], shared with the engine thread.
pub(crate) type SharedSession = Arc<Mutex<SessionState>>;

/// One connected client as published to `*multiplexer*` in Scheme.
#[derive(Default, Clone, Debug)]
pub struct MultiplexerClientInfoSnap {
    pub client_id: u64,
    pub user_label: String,
    pub device_name: String,
    pub access: String,
}

/// One connected remote host as published to `*multiplexer*` and `list-buffers`.
#[derive(Default, Clone, Debug)]
pub struct MultiplexerConnectedHostSnap {
    pub alias: String,
    pub url: String,
    pub connected: bool,
    pub host_name: String,
    pub cwd: String,
    pub buffer_count: usize,
    pub last_error: String,
}

/// One remote buffer entry advertised by a connected host.
#[derive(Default, Clone, Debug)]
pub struct MultiplexerRemoteBufferSnap {
    pub alias: String,
    pub full_name: String,
    pub remote_name: String,
    pub kind: String,
    pub modified: bool,
    pub read_only: bool,
    pub buf_id: u64,
}

/// Saved host summary published to Scheme (never exposes raw bearer tokens).
#[derive(Default, Clone, Debug)]
pub struct MultiplexerSavedHostSnap {
    pub alias: String,
    pub url: String,
    pub fingerprint: String,
    pub has_token: bool,
}

/// Effective multiplexer config published to Scheme (merges `config.json` with `Settings`).
#[derive(Default, Clone, Debug)]
pub struct MultiplexerConfigSnap {
    pub transport: String,
    pub device_name: String,
    pub auth_policy: String,
    pub allowlist: Vec<String>,
    pub local_port: u16,
    pub control_url: String,
    pub ephemeral: bool,
    pub auto_start: bool,
    pub auto_reconnect: bool,
}

/// Snapshot of one persistent paired device token (`tokens.json`).
#[derive(Default, Clone, Debug)]
pub struct MultiplexerPairedDeviceSnap {
    pub id: String,
    pub device_name: String,
    pub access: String,
    pub created_at: u64,
    pub last_seen: Option<u64>,
}

/// Live multiplexer host + client UI state published to Scheme (`scheme/multiplexer.scm`,
/// `scheme/helm.scm`, `scheme/ui-ibuffer.scm`).
#[derive(Default, Clone, Debug)]
pub struct MultiplexerUiSnapshot {
    pub host_active: bool,
    pub host_name: String,
    pub host_transport: String,
    pub host_state: String,
    pub host_url: String,
    pub host_auth_url: String,
    pub host_tailnet_ip: String,
    pub host_bind_addr: String,
    pub host_fqdn: String,
    pub host_fingerprint: String,
    pub host_owner_login: String,
    pub host_clients: Vec<MultiplexerClientInfoSnap>,
    pub paired_devices: Vec<MultiplexerPairedDeviceSnap>,
    pub pairing_code: String,
    pub pairing_uri: String,
    pub pairing_qr_path: String,
    pub pairing_ttl_secs: u64,
    pub shared_count: usize,
    pub excluded_count: usize,
    pub connected_hosts: Vec<MultiplexerConnectedHostSnap>,
    pub focused_host: String,
    pub remote_buffers: Vec<MultiplexerRemoteBufferSnap>,
    pub saved_hosts: Vec<MultiplexerSavedHostSnap>,
    pub config: MultiplexerConfigSnap,
}

/// One workspace tab group snapshot published to Scheme (`(tab-groups)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroupSnap {
    /// Stable workspace tab id (`WorkspaceTab::id`).
    pub id: u64,
    /// Display name matching the title-bar tab group label (disambiguated when
    /// multiple tab groups share a label).
    pub label: String,
    /// Whether this is the currently focused tab group.
    pub active: bool,
    /// Ordered, deduplicated buffer names belonging to this tab group.
    pub buffers: Vec<String>,
}

/// The published workspace tab groups, shared with the engine thread.
pub(crate) type SharedTabGroups = Arc<Mutex<Vec<TabGroupSnap>>>;

/// The published [`MultiplexerUiSnapshot`], shared with the engine thread.
pub(crate) type SharedMultiplexerUi = Arc<Mutex<MultiplexerUiSnapshot>>;

/// Interactive Scheme commands registered via `(register-command ...)` / `(define-command ...)`,
/// mirrored from Scheme so Rust callers (e.g. multiplexer `ListCommands`) see them alongside builtins.
pub(crate) type RegisteredCommands = Arc<Mutex<Vec<String>>>;

/// Every handle the engine thread's primitives share with the editor (and
/// with each other), bundled so they travel as one value: from
/// [`ScriptEngine::new`] into the engine thread and through registration.
#[derive(Clone, Default)]
pub(crate) struct EngineShared {
    pub(crate) queue: Queue,
    pub(crate) buffers: BufferNames,
    pub(crate) buffer_paths: BufferPaths,
    pub(crate) tab_groups: SharedTabGroups,
    pub(crate) mode_parents: ModeParents,
    pub(crate) snapshot: SharedSnapshot,
    pub(crate) markers: Markers,
    pub(crate) options: Options,
    pub(crate) session: SharedSession,
    pub(crate) multiplexer: SharedMultiplexerUi,
    pub(crate) registered_commands: RegisteredCommands,
    /// The id source shared by `make-process`, `make-terminal`, `dap-*`,
    /// `make-http-stream` and the async sockets (see [`IdGen`]). Each lives in
    /// its own editor-side map keyed by id, so it needn't share the marker
    /// counter.
    pub(crate) ids: IdGen,
}
