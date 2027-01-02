use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use gpui::{
    Bounds, Context, CursorStyle, ExternalPaths, FocusHandle, Keystroke, MouseButton, Pixels,
    Point, RenderImage, SharedString, Task, actions, div, point, prelude::*, px,
};
use notify_debouncer_mini::notify::RecommendedWatcher;
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher};
use unicode_segmentation::UnicodeSegmentation;

use crate::anvil::{AnvilEngine, AnvilOutcome};
use crate::buffer::Buffer;
use crate::element::{EditorElement, LineLayout};
use crate::lsp::{
    self, CompletionItem, Diagnostic, LanguageServer, LspClient, RawDiagnostic, SteelLsp,
};
use crate::mode::{Keymap, Mode, ModeRegistry, ModeStack};
use crate::script::{EditorCommand, ScriptEngine, ScriptOutcome};
use crate::sexp::{last_sexp, top_level_form_at};
use crate::terminal::{TermEvent, Terminal};
use crate::theme::Theme;
use highlights::highlight::{Highlighter, HlSpan};

mod anvil_repl;
mod buffers;
mod commands;
mod completion;
mod context_menu;
mod dap;
mod dispatch;
#[cfg(test)]
mod dispatch_tests;
mod editing;
mod editing_extras;
#[cfg(test)]
mod editing_tests;
mod emacs_input;
#[cfg(test)]
mod emacs_input_tests;
mod evil;
#[cfg(test)]
mod evil_e2e_tests;
mod ex;
mod files;
#[cfg(test)]
mod files_tests;
mod grammars;
mod grid;
#[cfg(test)]
mod grid_dedup_tests;
#[cfg(test)]
mod grid_editor_tests;
#[cfg(test)]
mod grid_regression_tests;
#[cfg(test)]
mod grid_tests;
mod helm;
mod hexbuf;
mod hexbuf_element;
#[cfg(test)]
mod hexbuf_tests;
mod indent;
mod input;
mod isearch;
mod json_print;
#[cfg(test)]
mod key_tests;
mod kill_ring;
#[cfg(test)]
mod lang_and_tools_e2e_tests;
mod lisp_indent;
mod lsp_methods;
mod mcp;
mod minibuffer;
mod modeline;
#[cfg(test)]
mod modes_e2e_tests;
mod multiplexer_client;
mod multiplexer_host;
mod narrow;
#[cfg(test)]
mod narrow_tests;
mod net;
mod overlays;
mod panes;
pub(crate) use panes::{PANE_ICON_TOOLTIP_DELAY, pane_icon_tooltip, pane_text_tooltip};
mod process;
mod prose_element;
mod prosebuf;
#[cfg(test)]
mod prosebuf_tests;
mod rectangle;
#[cfg(test)]
mod rectangle_tests;
mod registers;
mod remote;
#[cfg(all(test, unix))]
mod remote_tests;
mod render;
#[cfg(test)]
mod save_tests;
mod server;
mod session;
mod special_select;
#[cfg(test)]
mod special_select_tests;
mod structural;
mod surface_element;
mod terminal;
#[cfg(test)]
mod test_harness;
mod titlebar_menu;
mod undo;
use render::clamp_range;
mod vim;
mod winner;
mod wrap;

pub use emacs_input::{EMACS_INPUT_COMMANDS, EmacsInputCmd};
pub use helm::HelmView;
use helm::{HelmAction, HelmSession, HelmSource, helm_sources_from_specs, wrap_index};
use input::UargState;
use isearch::IsearchState;
use lisp_indent::{
    LispIndent, LispIndentRules, is_clojure_language, is_lisp_language, lisp_indent_for,
    lisp_indent_for_dialect,
};
use minibuffer::MinibufferHistory;
use modeline::{MlSeg, default_mode_line_format, parse_mode_line_format};
use overlays::{Overlays, shift_line_map};
use panes::{Child, WindowLayout, union_bounds};
use process::ProcessHandle;
use session::BoundedRing;
pub use structural::StructuralOp;
use terminal::{format_terminal_drop_paths, keystroke_to_event};
use undo::{UndoGrouping, UndoRecord, UndoTree};

// Keys that the OS treats specially are captured as GPUI actions (bound by
// [`key_bindings`]) rather than through the Scheme keymap, then delegated to the same commands.
actions!(
    editor,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        Home,
        End,
        Newline,
        Tab,
        SelectLeft,
        SelectRight,
        SelectAll,
    ]
);

/// The OS-special keys bound to the actions above, in the editor's key context.
pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding;
    vec![
        KeyBinding::new("backspace", Backspace, Some("Editor")),
        KeyBinding::new("delete", Delete, Some("Editor")),
        KeyBinding::new("left", Left, Some("Editor")),
        KeyBinding::new("right", Right, Some("Editor")),
        KeyBinding::new("up", Up, Some("Editor")),
        KeyBinding::new("down", Down, Some("Editor")),
        KeyBinding::new("home", Home, Some("Editor")),
        KeyBinding::new("end", End, Some("Editor")),
        KeyBinding::new("enter", Newline, Some("Editor")),
        KeyBinding::new("tab", Tab, Some("Editor")),
        KeyBinding::new("shift-left", SelectLeft, Some("Editor")),
        KeyBinding::new("shift-right", SelectRight, Some("Editor")),
        KeyBinding::new("cmd-a", SelectAll, Some("Editor")),
    ]
}

/// An action deferred until the user confirms it in a yes/no minibuffer.
/// The kill variants carry the buffer's name: the prompt is asynchronous, so
/// the active buffer may change (e.g. process output activating another
/// buffer) before the user answers.
#[derive(Clone)]
enum PendingAction {
    KillBuffer(String),
    KillBufferAndWindow(String),
    KillBufferAndWindowNamed(String),
    /// Close the active buffer with full pane → tab-group → window/app cascade.
    CloseActiveBuffer(String),
    /// Close workspace tab `tab_id` after confirming a modified exclusive buffer `name`.
    CloseWorkspaceTabBuffer {
        name: String,
        tab_id: u64,
    },
    /// Kill a modified remote multiplexer buffer on its host after confirmation.
    KillRemoteBuffer {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
        full_name: String,
    },
    /// Open this (very large) file as a grid anyway.
    OpenLargeGrid(String),
    /// Save this buffer although its file changed on disk since it was read.
    SaveOverChanged(String),
    /// `write-file` buffer `buffer` over the existing file `path`.
    WriteFile {
        buffer: String,
        path: String,
    },
}

/// Which way a search or a selection cycle moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Forward,
    Backward,
}

impl Direction {
    /// `Forward` when `forward`, else `Backward` — for callers that still hold
    /// a `bool` direction.
    pub(super) fn from_forward(forward: bool) -> Self {
        if forward {
            Self::Forward
        } else {
            Self::Backward
        }
    }

    pub(super) fn is_forward(self) -> bool {
        self == Self::Forward
    }
}

/// What a minibuffer read is for, deciding completion candidates and what
/// happens on submit.
#[derive(Clone)]
enum MinibufferPurpose {
    /// `M-x`: run the entered command name.
    ExecuteCommand,
    /// `C-x C-f`: visit the entered file path.
    FindFile,
    /// `C-x b`: switch to the entered buffer name.
    SwitchBuffer,
    /// Rename a specific local buffer (active or inactive) from the buffer switcher.
    RenameBuffer(String),
    /// Rename a remote multiplexer buffer on host `alias` (`buf_id`).
    RenameRemoteBuffer {
        alias: String,
        buf_id: crate::multiplexer::BufferId,
    },
    /// A yes/no confirmation gating `action`.
    Confirm(PendingAction),
    /// Quit-time save offer: saves all modified buffers then quits/closes,
    /// discards changes, or cancels. `relaunch`: the quit was requested by the
    /// update pill, so relaunch into the staged build once the quit goes ahead.
    /// `closing_window`: closing one window while others stay open.
    QuitSave {
        relaunch: bool,
        closing_window: bool,
    },
    /// LSP completion: replace the word at `completion_range` with the choice.
    CompleteAtPoint,
    /// evil `/` (forward) / `?` (backward) — regex search.
    Search(Direction),
    /// evil `d/pat` / `d?pat`: the search motion of a pending operator.
    OperatorSearch(Direction),
    /// Emacs `C-s` / `C-r` — incremental search. The query is read in the
    /// minibuffer and matched live on every keystroke (see `isearch_*`).
    Isearch,
    /// evil `:` — an ex command line (e.g. `%s/a/b/g`, `w`, `q`).
    ExCommand,
    /// Grid `gn` / `C-x g`: jump to a cell address (`C7`, `B2:D9`).
    GridGoto,
    /// Grid `/` (forward) / `C-r` / `?` (backward): search cell contents
    /// (regex).
    GridSearch(Direction),
    /// Incremental search across the active terminal's scrollback + viewport.
    TerminalSearch,
    /// Grid helix `s`: put a cursor on each selected cell matching a regex.
    GridSelectMatching,
    /// Saving a CSV grid that holds formulas: the `.xlsx` path to save as.
    GridSaveAsXlsx,
    /// Grid `grid-filter`: a filter for column `.0`.
    GridFilter(usize),
    /// Grid `grid-complete-cell`: the new value of cell `(row, col)`,
    /// completing against `completing_candidates`.
    GridComplete(usize, usize),
    /// Grid `grid-jump-to-column`: a column, completing on header names.
    GridColumn,
    /// `M-:` — evaluate the entered Steel expression, echoing the result.
    EvalExpression,
    /// `read-string`: call the named Steel fn with the entered text.
    SchemeCallback(String),
    /// `completing-read`: complete against `completing_candidates`, then call fn.
    SchemeCompleting(String),
    /// Dynamic `completing-read`: candidates come from a Scheme fn re-queried per
    /// keystroke (see `mb_dynamic`); shown as-is (the fn does the filtering).
    SchemeCompletingDynamic(String),
    /// `read-file-name`: file-path completion, then call fn with the path.
    SchemeReadFile(String),
    /// `y-or-n-p`: call fn with "yes" or "no".
    SchemeYesNo(String),
    /// First-trust confirmation for the grammar install at the front of
    /// `pending_grammar_installs`. `yes` records trust + installs; either way the
    /// next queued install (if any) is then prompted.
    ConfirmGrammarInstall,
}

/// One buffer's full state. The active buffer lives in [`Editor::active`];
/// the others are snapshots in [`Editor::inactive`]. Switching buffers swaps
/// whole [`Document`]s (see `snapshot_active` / `install_active`), so a
/// buffer-local field can never leak across a switch.
/// One `define-globalized-minor-mode`: while the `:global` mode `global` is
/// on, `turn_on` runs in each buffer; switching it off clears `mode`.
#[derive(Debug, Clone)]
struct GlobalizedMinor {
    global: String,
    mode: String,
    turn_on: String,
}

fn next_doc_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

struct Document {
    /// Stable monotonic buffer ID (used by the HTTPS buffer multiplexer).
    id: u64,
    /// Buffer name shown in the mode line (e.g. `*scratch*`, `main.scm`).
    name: String,
    /// File this buffer is visiting, if any.
    path: Option<PathBuf>,
    buffer: Buffer,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    mark_active: bool,
    undo: UndoTree,
    scroll_offset: Pixels,
    modes: ModeStack,
    highlighter: Option<Highlighter>,
    /// Unsaved changes since the last load/save.
    modified: bool,
    /// Set when a background command, AI agent request, or bound subprocess in
    /// this buffer finishes while the buffer is not focused. Cleared once the
    /// user focuses this buffer or starts new processing in it.
    has_unread_completion: bool,
    /// Set once an OS notification banner has been sent for this buffer while
    /// Macros was unfocused. Cleared only when the user focuses/interacts with
    /// the buffer or explicitly starts a new bound process, preventing repeat
    /// OS banner spam from oscillating background agents or watchers.
    banner_sent_since_focus: bool,
    /// `read-only-mode`: the text can't be changed (set on visiting a file we
    /// can't write).
    read_only: bool,
    /// Whether this buffer's mode hooks have run (Emacs: once per buffer).
    hooks_ran: bool,
    /// The `:init-value` minor modes this buffer has decided init state for
    /// (per-mode marks): a mode registered LATE still reaches this buffer
    /// (Emacs's `:init-value` is retroactive), while an explicit toggle —
    /// including a disable before the first init push — stays sticky; the
    /// mark is set on first application and by every explicit toggle
    /// (`set_minor_mode`).
    init_minors_done: std::collections::HashSet<String>,
    /// Globalized minor modes whose TURN-ON already ran in this buffer since
    /// the global mode was last switched on (once per buffer per enable).
    globalized_ran: Vec<String>,
    /// When `Some(mode)`, this is a read-only program-generated buffer (the
    /// magit pattern): plain keys are commands resolved against `mode`'s keymap
    /// rather than self-inserting.
    special: Option<String>,
    /// Per-line whole-line face overrides, by line index (special buffers).
    line_faces: HashMap<usize, SharedString>,
    /// Per-line icons (char column to paint at, asset name, optional tint face —
    /// `None` takes the line's face), for special buffers like the file tree.
    /// Mirrors `line_faces`.
    line_icons: HashMap<usize, Vec<(usize, SharedString, Option<SharedString>)>>,
    /// Gutter dot faces by line index — breakpoint signs (`set-gutter-dot`,
    /// dap.scm). Mirrors `line_faces`.
    gutter_dots: HashMap<usize, SharedString>,
    /// Per-line inline image: `line -> image file path`. The decoded bitmap lives
    /// in the editor-wide [`Editor::image_cache`]; this just records which lines
    /// display which image (Org inline images / LaTeX previews).
    line_images: HashMap<usize, (PathBuf, usize)>,
    /// For remote multiplexed Writer (`prose-mode`) buffers: maps each Markdown
    /// image `src` string to its locally cached blob path fetched from the host
    /// via `GET /v1/blobs/{sha256}`.
    prose_remote_blobs: HashMap<String, PathBuf>,
    /// Overlays / text properties / folds for this buffer.
    overlays: Overlays,
    /// Buffer-local variables (Scheme `buffer-local-set`/`-get`).
    locals: HashMap<String, String>,
    /// Working-tree-vs-HEAD gutter marks by line index (git-gutter / diff-hl),
    /// recomputed by `magit-gutter-refresh`. Mirrors `line_faces`.
    diff_marks: HashMap<usize, DiffMark>,
    /// Copilot-style inline suggestion (`ghost-text-show`), if one is showing.
    ghost: Option<GhostText>,
    /// For a grid buffer (a CSV/TSV shown as a spreadsheet): its data and
    /// view. The rope above stays empty; see [`Document::save_bytes`].
    grid: Option<Box<grid::GridDoc>>,
    /// A grid shown as raw text (`grid-toggle-view`): what only the grid
    /// holds, put back when it turns into a grid again.
    grid_stash: Option<Box<grid::GridStash>>,
    /// For a hex buffer (a binary file shown as bytes): its data and view.
    /// The rope above stays empty; see [`Document::save_bytes`].
    hex: Option<Box<hexbuf::HexDoc>>,
    /// For a prose / writer buffer (Markdown rendered on a typographic writing
    /// surface): its view settings, parsed blocks, and writing telemetry. The
    /// rope above remains the single source of truth.
    prose: Option<Box<prosebuf::ProseDoc>>,
    /// Stashed prose settings saved across a `C-c C-t` toggle to raw Markdown.
    prose_stash: Option<Box<prosebuf::ProseStash>>,
    /// For the ANVIL REPL buffer: where its editable input region starts (see
    /// [`anvil_repl`]). Moves with edits like a marker.
    repl_input: Option<usize>,
    /// The accessible portion while narrowed (Emacs `narrow-to-region`), as
    /// byte offsets; `None` when the whole buffer is accessible. See [`narrow`].
    narrow: Option<Range<usize>>,
    /// Remote multiplexer buffer handle when this buffer proxies a remote host.
    remote: Option<Box<multiplexer_client::RemoteDocHandle>>,
    /// Explicit tab/header icon name override set via `(set-buffer-icon …)`.
    tab_icon: Option<String>,
    /// Explicit title-bar visibility tier override set via `(set-buffer-tab-tier …)`.
    tab_tier: Option<crate::tab_icons::PluginTabTier>,
}

impl Document {
    /// The bytes this buffer saves as: the serialized workbook for a grid,
    /// the rope's text otherwise. Every write path goes through here, so an
    /// inactive grid can never be saved as its (empty) rope.
    ///
    /// A CSV grid holding formulas or formatting can't be written — CSV
    /// stores neither — so it's an error naming the fix (save it as `.xlsx`).
    /// Mark this document cleanly saved after writing its bytes to disk.
    pub(super) fn mark_saved(&mut self) {
        if let Some(g) = self.grid.as_deref_mut() {
            g.saved_externally();
        }
        if let Some(h) = self.hex.as_deref_mut() {
            h.saved();
        }
        self.modified = false;
    }

    fn save_bytes(&self) -> std::io::Result<Vec<u8>> {
        if let Some(h) = &self.hex {
            return Ok(h.data.bytes().to_vec());
        }
        match &self.grid {
            // Only part of a big file is parsed yet: saving now would cut it.
            Some(g) if g.loading.is_some() => Err(std::io::Error::other(format!(
                "{} is still loading — save it once the load finishes",
                self.name
            ))),
            Some(g) if g.csv_blocked() => Err(std::io::Error::other(format!(
                "{} has {}, which CSV can't store — save it as .xlsx",
                self.name,
                g.csv_would_lose().unwrap_or("formulas")
            ))),
            Some(g) if !g.xlsx.lossy.is_empty() => Err(std::io::Error::other(format!(
                "{} has {}, which saving over it would lose — save a copy with :w",
                self.name,
                g.xlsx.lossy.join(", ")
            ))),
            Some(g) => match g.encoding_error() {
                Some(e) => Err(std::io::Error::other(e)),
                None => Ok(g.bytes()),
            },
            None => Ok(self.buffer.full_text().into_bytes()),
        }
    }
}

/// The URI identifying `doc` for LSP. File buffers use a `file://` URI;
/// unsaved buffers (e.g. `*scratch*`) get a stable `untitled:` URI so they can
/// still be served (the built-in Steel LSP just uses it as a key).
fn document_uri(doc: &Document) -> String {
    match doc.path.as_deref() {
        Some(path) => lsp::path_to_uri(path),
        None => format!("untitled:{}", doc.name),
    }
}

/// A copilot-style inline suggestion: display-only text rendered dim at point.
/// It occupies no buffer bytes (offsets, search, undo, and save are untouched)
/// and is deliberately ephemeral — any edit clears it (see [`Editor::edit`]),
/// and it only renders while point still sits at `at` (see
/// [`Editor::ghost_at`]), so cursor motion hides it without hooking every
/// movement path.
struct GhostText {
    /// Byte offset of point when the ghost was shown.
    at: usize,
    text: String,
}

/// A column-block highlight for the renderer (see [`Editor::pane_visual_block`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockSel {
    /// Evil block-wise Visual (`C-v`): rows `top..=bottom`, CHARACTER columns
    /// `left..=right` (inclusive, vim semantics).
    Chars {
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
    },
    /// Emacs `rectangle-mark-mode` (`C-x SPC`): rows `top..=bottom` between
    /// the `(mark, point)` byte offsets, whose DISPLAY columns (tabs, wide
    /// chars) bound the strip, right edge exclusive.
    Display {
        top: usize,
        bottom: usize,
        corners: (usize, usize),
    },
}

/// A working-tree-vs-HEAD change marker for one buffer line — the git-gutter /
/// diff-hl feature. Computed by [`crate::git::git_diff_marks`] and painted in
/// the line-number gutter's far-left edge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiffMark {
    /// New since HEAD — a full-height bar (`magit-gutter-added`).
    Added,
    /// Content changed since HEAD — a full-height bar (`magit-gutter-modified`).
    Modified,
    /// One or more lines were deleted just above this one — a small wedge at the
    /// line's top edge (`magit-gutter-removed`). Deletions own no line of their
    /// own, so the mark rides the line that now follows the removed text.
    Removed,
}

/// A decoded raster image kept in the editor-wide cache, with its intrinsic
/// pixel size so the layout can compute how many rows it needs.
#[derive(Clone)]
struct CachedImage {
    data: Arc<RenderImage>,
    width: u32,
    height: u32,
}

/// Inline images wider than this (logical px) are scaled down to fit; narrower
/// ones display at their natural size. A fixed cap (rather than the pane width)
/// keeps row-height math independent of window size, so folds/scroll/cursor all
/// stay consistent. Content past the pane edge is clipped by the viewport mask.
const INLINE_IMAGE_MAX_WIDTH: f32 = 600.0;

/// Cap on the `*Messages*` scrollback ring (every `echo` appends here).
const MESSAGES_CAP: usize = 1000;

/// Cap (in lines) on an inactive log buffer (`*Messages*` / `*lsp-log*`) —
/// trimmed from the front so background streaming can't grow it unboundedly.
const LOG_BUFFER_LINES_CAP: usize = 5000;

/// The shared "this buffer has no ready language server" echo, used by every
/// LSP entry point that can't dispatch.
pub(super) const NO_LSP_FOR_BUFFER: &str = "No language server for this buffer";

/// How long a save waits on the server's format-on-save response before
/// writing the buffer unformatted.
const FORMAT_ON_SAVE_TIMEOUT: Duration = Duration::from_secs(3);

/// An active minibuffer prompt: a single-line input read in the echo area.
struct Minibuffer {
    prompt: String,
    input: String,
    /// Byte offset of point within `input`.
    cursor: usize,
    /// Transient hint shown after the input (e.g. completion feedback).
    message: String,
    purpose: MinibufferPurpose,
    /// When set, C-g/Escape cannot abort this read — it stays open until the
    /// user submits an answer. Used for permission prompts that must resolve a
    /// pending request (a dropped read would strand the requester forever).
    sticky: bool,
    /// Set for a secret read (`read-passwd`): the input renders as `•`, never
    /// enters or browses history, is passed untrimmed, and is dispatched as a
    /// secret call (errors can't echo it). Holding the guard keeps macOS
    /// Secure Event Input on for exactly as long as this read is open.
    secret: Option<crate::secure_input::SecureInputGuard>,
    /// Steel fn called with "" when this read ends WITHOUT a submit — C-g, or
    /// displaced by another read — so a caller waiting on it can unwind.
    on_cancel: Option<String>,
    /// Selected action index in the top close-confirmation sheet.
    confirm_selected: usize,
}

/// A snapshot of the active minibuffer for rendering, split at the cursor.
pub struct MinibufferView {
    pub prompt: String,
    pub before: String,
    pub after: String,
    pub message: String,
}

/// One selectable action in the top close-confirmation sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseConfirmAction {
    /// Save the modified buffer to disk, then close it.
    SaveAndClose,
    /// Discard unsaved changes and close the buffer.
    DiscardAndClose,
    /// Cancel closing and keep the buffer open.
    Cancel,
}

/// One rendered row in [`CloseConfirmSheetView`].
#[derive(Clone, Debug)]
pub struct CloseConfirmItem {
    pub action: CloseConfirmAction,
    pub label: String,
    pub description: String,
    pub shortcut: &'static str,
    pub destructive: bool,
    pub selected: bool,
}

/// Snapshot of the top confirmation sheet shown when closing a modified buffer
/// requires confirmation.
#[derive(Clone, Debug)]
pub struct CloseConfirmSheetView {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<CloseConfirmItem>,
}

/// Filesystem watching (auto-revert + dired-sidebar/dired live refresh),
/// reconciled as a unit by [`Editor::reconcile_watches`].
struct FsWatchState {
    /// The debounced OS watcher. Its background thread forwards each coalesced
    /// batch onto `task`; dropping it stops all watches. `None` if the platform
    /// watcher failed to initialise (the feature then silently no-ops).
    debouncer: Option<Debouncer<RecommendedWatcher>>,
    /// Keeps the FS-event drain task alive.
    task: Option<Task<()>>,
    /// Paths currently registered with the watcher (visiting files + watched
    /// dirs), so `reconcile_watches` adds/removes only the delta.
    watched: HashSet<PathBuf>,
    /// Directories to watch on behalf of each Scheme owner (`dired-sidebar`, `dired`).
    /// Replace-per-owner via `(watch-directories owner dirs)`.
    owners: HashMap<String, Vec<PathBuf>>,
    /// Flattened union of `owners`' values, for O(1) "is this changed path
    /// inside a watched dir?" membership tests in `on_fs_events`.
    dirs: HashSet<PathBuf>,
    /// Recursive watches (whole subtree), keyed by Scheme owner — for magit
    /// watching a repo root. Reconciled with `RecursiveMode::Recursive`.
    tree_owners: HashMap<String, Vec<PathBuf>>,
    /// Flattened recursive roots, for descendant matching in `on_fs_events`.
    trees: HashSet<PathBuf>,
    /// Paths currently watched recursively (delta tracking, mirrors `watched`).
    watched_recursive: HashSet<PathBuf>,
}

/// Drag-select autoscroll. While the pointer is held near/past the top or
/// bottom edge during a drag-selection, a self-rescheduling timer scrolls the
/// view and extends the selection. `dy` is the signed per-tick velocity in
/// pixels (0 = idle), `pos` the last pointer position to re-hit-test from, and
/// `active` guards against spawning more than one timer chain at a time.
struct AutoscrollState {
    active: bool,
    dy: f32,
    pos: Point<Pixels>,
}

/// A press in a special buffer that has a `mouse-1` binding. As in Emacs
/// (`mouse-1-click-follows-link`), the binding runs on the release only when
/// the pointer stayed within [`CLICK_SLOP`] of `origin`; a press that moves
/// further is a drag and selects text instead.
struct SpecialClick {
    origin: Point<Pixels>,
    expr: String,
}

/// How far (in pixels, either axis) the pointer may move between press and
/// release and still count as a click rather than a drag.
const CLICK_SLOP: f32 = 4.0;

/// Whether the pointer moved far enough from `origin` to make a press a drag.
fn past_click_slop(origin: Point<Pixels>, now: Point<Pixels>) -> bool {
    (f32::from(now.x) - f32::from(origin.x)).abs() > CLICK_SLOP
        || (f32::from(now.y) - f32::from(origin.y)).abs() > CLICK_SLOP
}

/// Cursor blink state, mutated as a unit by the blink timer chain.
struct BlinkState {
    /// Whether the cursor is currently shown. Always true when `cursor-blink`
    /// is off. Toggled by a self-rescheduling timer and reset to true on every
    /// keystroke (so the cursor stays solid while typing).
    visible: bool,
    /// Bumped on each keystroke to invalidate in-flight blink timers, so the
    /// blink chain restarts from "shown" after activity (and old chains die).
    token: u64,
    /// Whether the OS window is active (focused). The cursor only blinks while
    /// active; when the window loses focus the blink stops and the cursor holds
    /// steady (shown).
    window_active: bool,
    /// Subscription to window activate/deactivate, set up lazily on first
    /// render (kept alive by storing it). Drives `window_active`.
    observer: Option<gpui::Subscription>,
}

/// The marker pair backing one secondary (multiple-cursors / Helix) selection:
/// `head` is the moving cursor end, `anchor` the fixed end. For a bare cursor
/// the anchor marker sits on the head (empty selection, no highlight); Helix's
/// selection-first model sets them apart so each secondary selection paints its
/// own span. Both are ids in the script engine's marker store, so they track
/// their positions across edits.
#[derive(Clone, Copy)]
struct SelectionMarkers {
    head: u64,
    anchor: u64,
}

/// A text editor over a single [`Buffer`], with a stack of active [`Mode`]s and
/// an embedded [`ScriptEngine`]. This is the GPUI entity that owns all buffer
/// state; the [`EditorElement`] only draws it.
pub struct Editor {
    /// The active buffer's full state ([`Document`]): text, selection, undo,
    /// modes, highlighter, overlays, and per-line decorations. Switching
    /// buffers swaps this whole value with an entry of `inactive` (see
    /// `snapshot_active` / `install_active`), so per-buffer state can never
    /// leak across a switch.
    active: Document,
    pub focus_handle: FocusHandle,
    remote_scope: crate::remote::RemoteScope,
    pub script: ScriptEngine,
    /// Drains async script outcomes from the engine thread onto the foreground.
    script_task: Option<Task<()>>,
    /// The ANVIL REPL: a second, independent Steel interpreter (see
    /// [`crate::anvil`]). Used by `anvil-eval` to run forms in an isolated,
    /// interruptible image without touching the config engine.
    pub anvil: AnvilEngine,
    /// Drains async ANVIL REPL results onto the foreground.
    anvil_task: Option<Task<()>>,
    /// User Lisp indent rules by head symbol (`lisp-indent-rule`).
    lisp_indent_rules: LispIndentRules,
    /// Forms submitted in the ANVIL REPL, oldest first (M-p / M-n).
    anvil_history: Vec<String>,
    /// The history entry M-p / M-n last recalled, if any.
    anvil_history_pos: Option<usize>,
    /// The operator the REPL's eldoc last looked up (re-query on change only).
    anvil_eldoc_last: Option<String>,
    /// Global key bindings, shared across all buffers.
    keymap: Keymap,
    /// Echo-area message (the minibuffer line).
    pub status: SharedString,

    is_selecting: bool,
    /// A press in a special buffer whose `mouse-1` binding waits for the
    /// release — see [`SpecialClick`].
    special_click: Option<SpecialClick>,
    /// The special buffer holding a keyboard selection (evil/helix `v`), if
    /// any — see `special_select.rs`.
    special_select: Option<String>,
    /// Drag-select autoscroll state — see [`AutoscrollState`].
    autoscroll: AutoscrollState,
    /// Scrollback of echo-area messages (Emacs `*Messages*`), capped. Every
    /// `echo` appends here so transient status can be reviewed later.
    messages: BoundedRing,
    /// Messages echoed since startup (the ring above drops old ones), so the
    /// MCP `press_keys` tool can tell which messages its keys produced.
    echo_count: usize,
    /// The MCP server (src/mcp.rs), when the `mcp-server` option is on.
    mcp: Option<mcp::McpState>,
    /// While applying a batch of Scheme commands (`init.scm`, `eval`, etc.),
    /// defer `reconcile_mcp_server` until the batch completes so setting
    /// `mcp-server`, `mcp-server-port`, and `mcp-server-token` together starts
    /// the server once on the final port/token instead of binding default port
    /// 7811 first.
    mcp_reconcile_deferred: bool,
    mcp_reconcile_pending: bool,
    multiplexer_host: Option<multiplexer_host::MultiplexerHostState>,
    multiplexer_clients: multiplexer_client::MultiplexerClientManager,
    /// The window this editor renders in, recorded on first render: the MCP
    /// `press_keys` tool dispatches keystrokes through it.
    window_handle: Option<gpui::AnyWindowHandle>,
    /// Its request log, shown by `M-x mcp-server-info` (capped).
    mcp_log: BoundedRing,
    /// Captured stderr from external language servers (Emacs-style `*lsp-log*`),
    /// capped — the only window into why a server failed/crashed.
    lsp_log: BoundedRing,
    /// The diagnostic message currently echoed because the pointer is hovering
    /// it — so a later move off the diagnostic clears only our own echo.
    hover_message: Option<SharedString>,
    /// electric-pair-mode: auto-insert a closing delimiter after a typed opener.
    electric_pair: bool,
    /// Active yasnippet session: (field marker id, placeholder byte length) in
    /// tab order, plus the current field index. Empty when no snippet is active.
    snippet_fields: Vec<(u64, usize)>,
    snippet_index: usize,
    /// avy jump hints: (byte offset, label) painted over the buffer until a jump
    /// is made (or cleared). Empty when avy isn't active.
    avy_hints: Vec<(usize, SharedString)>,
    /// Secondary selections (multiple-cursors / Helix), each a head+anchor
    /// marker pair so they ride along on edits via the marker store. Edits
    /// (typed text, newline, delete) are replicated to each head. Empty when
    /// only the primary cursor is active.
    extra_cursors: Vec<SelectionMarkers>,
    /// When true the modal layer resolves plain keys against the `helix-*`
    /// keymaps instead of the `evil-*` ones (Helix's selection-first bindings,
    /// installed by scheme/helix.scm). The Normal/Insert state machine itself is
    /// shared with evil; only the keymap names change.
    modal_helix: bool,
    /// Mode name -> Steel functions to run when that mode is enabled.
    hooks: HashMap<String, Vec<String>>,
    /// Mode definitions registered from Scheme (`register-mode`): derivation
    /// parent + language, consulted when a mode becomes major so the stack is
    /// built from the ancestry (keymaps/hooks/grammar inherit down the chain).
    mode_registry: ModeRegistry,
    /// `define-globalized-minor-mode` wiring: (global mode, buffer-local
    /// mode, TURN-ON function), consulted while the global mode is on.
    globalized_minors: Vec<GlobalizedMinor>,
    /// User `add-auto-mode` entries (pattern → command NAME), later-registered
    /// first. Consulted by `open_file` before the built-in extension→language
    /// detection.
    auto_modes: Vec<(String, String)>,
    /// Point's buffer line at the last `post-command-hook` fire, so the hook runs
    /// once per cursor-line change rather than on every intra-command move.
    last_hook_line: Option<usize>,
    /// Scheme completion-at-point functions, tried in order before LSP.
    capf_functions: Vec<String>,

    kill_ring: Vec<String>,
    kill_index: usize,
    last_yank: Option<Range<usize>>,
    last_was_yank: bool,
    /// Open undo groups (see [`UndoGrouping`]): while one is open, edits
    /// append to one undo node.
    undo_grouping: UndoGrouping,

    /// Keys accumulated in an in-progress prefix sequence (e.g. after `C-x`).
    pending_keys: Vec<String>,
    /// Emacs universal-argument (`C-u` / `M-<digit>`) state — see [`UargState`].
    uarg: UargState,
    /// Mark rings, text scale, overwrite-mode, `C-q`, `C-x z` — see
    /// [`emacs_input`].
    emacs: emacs_input::EmacsInputState,
    /// Vim/Helix count prefix being typed in Normal/Visual state (`3` in `3dd`).
    /// Accumulates digits until a binding resolves, which then runs that many
    /// times. Distinct from [`UargState`]: the evil layer swallows plain keys
    /// before the universal-argument layer ever sees them, and `C-u` is bound to
    /// half-page scroll under evil, so Emacs's prefix arg can't serve here.
    modal_count: Option<usize>,
    /// The active minibuffer prompt, if a read is in progress.
    minibuffer: Option<Minibuffer>,
    /// Candidates for an active completing minibuffer (`completing-read`, the
    /// grid's cell/column reads, LSP `CompleteAtPoint`).
    completing_candidates: Vec<String>,
    /// Shared minibuffer input history — see [`MinibufferHistory`].
    minibuffer_history: MinibufferHistory,
    /// For a dynamic `completing-read` (candidates from a Scheme fn): the fn name
    /// and the latest query id, re-dispatched per keystroke. `None` otherwise.
    mb_dynamic: Option<(String, u64)>,

    /// Set whenever point moves and the view should follow it (`ensure_cursor_visible`),
    /// consumed by the post-paint `reconcile_cursor_scroll`. Gating the reconcile on
    /// this flag means it only corrects the scroll right after a cursor move — it does
    /// NOT fight a passive repaint, so a mouse-wheel scroll away from the cursor sticks
    /// instead of being yanked back to the (unmoved) cursor.
    cursor_follow_pending: bool,
    /// Set when a downward wheel scroll hits the current `max_scroll_offset`
    /// clamp, so if `record_pane_wrap_measurements` subsequently discovers that
    /// newly painted bottom lines wrap taller than estimated, scroll follows
    /// them to the true bottom instead of stopping a row short.
    scroll_pinned_bottom: bool,
    /// Horizontal scroll of the selected pane, in pixels. Always 0 when word-wrap
    /// is on; otherwise it shifts long lines left so off-screen text is reachable.
    h_scroll_offset: Pixels,
    lines: Vec<LineLayout>,
    last_bounds: Option<Bounds<Pixels>>,
    line_height: Pixels,
    viewport_height: Pixels,
    /// Text-area width of the selected pane (past the gutter), for h-scroll clamp.
    viewport_width: Pixels,
    /// One monospace character's advance, reported by the renderer — used to
    /// follow the cursor horizontally when word-wrap is off.
    char_width: Pixels,
    /// Last measured `(cols, rows)` of the selected pane's text area, used to
    /// publish `(window-columns)` / `(window-rows)` and fire
    /// `window-resize-hook` only when cell dimensions actually change.
    last_viewport_cells: (usize, usize),
    /// Mirror of the `word-wrap` setting, cached from the renderer so the
    /// (cx-less) scroll helpers can branch on it.
    word_wrap: bool,
    /// Mirror of `scroll-margin` (vertical scrolloff in visual lines).
    scroll_margin: usize,
    /// Mirror of `hscroll-margin` (horizontal scroll margin in characters).
    hscroll_margin: usize,
    /// Mirror of `tab-width` for horizontal scroll display-column math.
    tab_width: usize,
    /// Mirror of `completion-case-insensitive` for live popup filtering.
    completion_case_insensitive: bool,
    /// Mirror of `completion-fuzzy` for live popup filtering.
    completion_fuzzy: bool,

    /// Grammar installs from untrusted repos awaiting first-trust confirmation
    /// (see `install_grammar`). A queue, not a single slot, so several
    /// `install-language` calls in one `init.scm` each get prompted in turn
    /// rather than clobbering one another. The front is the one being prompted.
    pending_grammar_installs: VecDeque<highlights::grammar::InstallSpec>,

    /// Process cwd, resolved once at startup (the editor never `chdir`s). Used as
    /// the fallback `default-directory` for fileless buffers so `publish_point`
    /// doesn't make a `current_dir` syscall on every snapshot publish.
    process_cwd: String,
    /// Files whose async `find_file` read is in flight, by canonical path — a
    /// second visit of the same file meanwhile is dropped instead of racing
    /// to create a duplicate buffer.
    pending_opens: HashSet<PathBuf>,
    /// Native file explorer actions queued from Scheme for the owning Workspace.
    pending_file_explorer: Vec<crate::workspace::FileExplorerCommand>,
    /// Other open buffers (snapshots), most-recently-used last.
    inactive: Vec<Document>,

    // --- LSP (one server per language, many at once) ---
    /// Configured servers: LSP language id -> launch command (from `set-lsp`).
    lsp_commands: HashMap<String, lsp_methods::LspCommand>,
    /// Per-language `initializationOptions` JSON sent in `initialize`.
    lsp_init_options: HashMap<String, serde_json::Value>,
    /// Per-language workspace settings JSON pushed via `didChangeConfiguration`
    /// and served in response to `workspace/configuration`.
    lsp_settings: HashMap<String, serde_json::Value>,
    /// File extension -> server key / config language (from `set-extension`).
    extensions: HashMap<String, String>,
    /// File extension -> wire `languageId` sent in `didOpen` (from
    /// `set-language-id`). Distinct from `extensions`: several extensions can
    /// share one server (e.g. `ts`/`tsx` → the `typescript` server) yet must
    /// announce different ids (`typescript` vs `typescriptreact`) so the server
    /// parses JSX. Falls back to the server key when unset.
    language_ids: HashMap<String, String>,
    /// Running servers, keyed by language id.
    servers: HashMap<String, LspServer>,
    /// Latest diagnostics per URI, in LSP coordinates (any server).
    diagnostics: HashMap<String, Vec<RawDiagnostic>>,
    /// Jump targets `(uri, line, character)` for the rows of the current
    /// `*lsp-xref*` / `*lsp-symbols*` list buffer (RET visits row N's target).
    xref_targets: Vec<(String, usize, usize)>,
    /// Location ring for jump-back (`xref-pop-marker`, Emacs `pop-tag-mark`):
    /// `(path, byte offset)` pushed before each definition/reference jump.
    xref_marker_stack: Vec<(Option<PathBuf>, usize)>,
    /// Code actions backing the rows of the current `*lsp-actions*` buffer.
    code_actions: Vec<lsp::CodeAction>,
    /// The buffer `code_actions` were requested in — where applying one must
    /// return to before editing.
    code_actions_source: Option<String>,
    /// Languages whose buffers are LSP-formatted on save (set via the Scheme
    /// `lsp-language` config / `(set-lsp-format-on-save …)`).
    lsp_format_on_save: HashSet<String>,
    /// Saves waiting on an LSP format response, keyed by the formatted
    /// document's URI → the token its `Format` request carries. The response
    /// (or the timeout, or the server dying) writes THAT document — not
    /// whichever buffer happens to be active by then.
    formatting_for_save: HashMap<String, u64>,
    /// Source of `formatting_for_save` tokens, so a stale timeout or a late
    /// response can't complete a newer save of the same file.
    format_save_seq: u64,
    /// In-flight `$/progress` reports, `(language:token, title, text)` in
    /// begin order; the newest is shown in the `lsp-progress` mode-line slot.
    lsp_progress: Vec<(String, String, String)>,
    /// Replacement range for the active completion minibuffer (its candidates
    /// are in `completing_candidates`).
    completion_range: Option<Range<usize>>,
    /// The in-buffer completion popup (corfu-style), when active.
    completion_popup: Option<CompletionPopup>,
    /// An auto-triggered completion request is in flight (suppresses duplicate
    /// requests and the "no completions" echo while typing).
    completion_auto_pending: bool,
    /// Buffer state the in-flight async completion request was made against
    /// (see [`completion::CompletionStamp`]); a stale reply is dropped.
    completion_stamp: Option<completion::CompletionStamp>,
    /// The active Helm selection session, if any.
    helm: Option<HelmSession>,
    /// Monotonic id for dynamic-candidate queries (stale results are dropped).
    /// Shared by Helm sessions and dynamic `completing-read`s, so it outlives
    /// any one session.
    helm_query_counter: u64,
    /// Modal-editing (evil) state.
    evil: EvilState,
    /// Vim `r` replace-pending: armed by `evil-replace-char`, it makes the very
    /// next printable keystroke overwrite the character under the cursor instead
    /// of being dispatched as a command. Cleared by that keystroke or `Escape`.
    evil_replace_pending: bool,
    /// How many chars the pending `r` overwrites (`3rx`).
    evil_replace_count: usize,
    /// Vim grammar state: pending operator, `%c` capture, … (see vim.rs).
    vim: vim::VimState,
    /// The count published to Scheme as `(prefix-count)` while a count-aware
    /// command is dispatched (0 otherwise).
    prefix_count: usize,
    /// `rectangle-mark-mode` (`C-x SPC`) is on; see [`Self::rect_mark_active`].
    rect_mark: bool,
    /// Command names that take their count via `(prefix-count)` instead of
    /// being run N times (`set-count-aware!`).
    count_aware: HashSet<String>,
    /// A counted Scheme command still repeating (see `dispatch_counted`).
    count_repeat: Option<CountRepeat>,
    /// While applying repetition 2..N of a counted command: kills append to the
    /// newest kill-ring entry so `3dd` then `p` puts back all three lines.
    kill_append: bool,
    /// Set when a kill was appended, so the combined text reaches the clipboard.
    kill_appended: bool,
    /// A `read-char` capture in flight: the Scheme callback the very next
    /// printable keystroke is passed to (vim `f`/`t`/`F`/`T` char-find and
    /// friends). Cleared by that keystroke; any non-text chord cancels.
    read_char_pending: Option<String>,
    /// A sticky `read-key-start` capture: the Scheme callback EVERY keystroke
    /// is passed to (as a key name) until `read-key-stop` / Escape / C-g.
    /// query-replace's y/n/!/q dialog runs on it.
    read_key_pending: Option<String>,
    /// Undo state recorded by `(undo-amalgamate-begin)`; the matching end
    /// squashes every undo node added since into one.
    undo_amalgamate: Option<UndoBase>,
    /// True until startup config (bundled scripts + `init.scm`) has been applied.
    /// While set, plain keystrokes are swallowed so they can't self-insert before
    /// `(evil-mode)` runs — the window can be revealed by the load watchdog before
    /// config finishes, and a stray `j`/`k` in that gap must not land as text.
    config_pending: bool,
    /// True while evaluating the user's `init.scm` so any `set-option`,
    /// `load-theme`, or modal-mode calls are recorded as `UserConfigOverrides`
    /// for the Settings GUI.
    evaluating_user_config: bool,
    /// The last `/`/`?` or `C-s` regex, for `n`/`N` repeat and match highlight.
    search_query: Option<String>,
    /// The compiled `search_query`, reused across frames (the match highlight
    /// asks every paint; recompiling the regex each time was pure waste).
    search_regex: std::cell::RefCell<Option<(String, regex::Regex)>>,
    /// Direction of the last evil `/` (true) or `?` (false) search, so `n`
    /// repeats it in the same direction and `N` in the opposite (vim semantics).
    evil_search_forward: bool,
    /// Whether the last evil yank/delete was line-wise (`yy`/`dd`) rather than
    /// character-wise (`yw`/visual). Decides how `p`/`P` paste.
    evil_yank_linewise: bool,
    /// Incremental-search (`C-s`) transient state — `Some` exactly while an
    /// `Isearch` minibuffer is open (see [`IsearchState`]).
    isearch: Option<IsearchState>,
    /// The last completed `C-s` string, so an empty `C-s` recalls it (Emacs).
    /// Lives outside [`Self::isearch`]: it must survive the search closing.
    last_isearch: Option<String>,
    /// Search ring + command history kept for session persistence (savehist).
    session: session::SessionRings,
    /// winner-mode's window-layout history (`C-c left` / `C-c right`).
    winner: winner::Winner,
    /// `C-l` (recenter-top-bottom) cycle position: 0 = middle, 1 = top, 2 = bottom.
    /// Advances on each consecutive press; resets when point has moved since.
    recenter_cycle: usize,
    /// Point at the last `C-l`, to detect a fresh (non-consecutive) invocation.
    recenter_point: usize,
    /// Decoded inline images, shared across buffers and keyed by file path so a
    /// re-scan (toggle) reuses the bitmap instead of re-decoding. Not swapped on
    /// buffer switch — it's a process-wide bitmap cache.
    image_cache: HashMap<PathBuf, CachedImage>,
    /// Image paths currently decoding on a background thread (prevents spawning
    /// duplicate decodes across back-to-back paints).
    image_loading: HashSet<PathBuf>,
    /// Image paths whose last decode failed, keyed by file mtime so a failed
    /// image isn't re-decoded every frame unless replaced on disk.
    image_failed: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// The open transient popup, if any (the magit / `transient.el` pattern).
    transient: Option<TransientState>,
    /// The open right-click context menu, if any.
    context_menu: Option<context_menu::ContextMenuState>,
    /// Monotonic token pairing async spell/grammar & LSP quick-fix replies with
    /// the context menu instance that requested them.
    context_menu_seq: u64,
    /// The built-in default title-bar buffer switcher pill and its grouped
    /// local + remote multiplexer buffer popover.
    buffer_switcher: BufferSwitcherState,
    /// State for the title-bar `+` hold-click new-buffer dropdown menu.
    new_buffer_menu: NewBufferMenuState,
    /// Most recently computed viewport height cap (px) for the buffer switcher
    /// scrollable list, used by keyboard navigation and open-scroll-to-active.
    buffer_switcher_max_viewport_height: std::cell::Cell<f32>,
    /// Named mode-line registers written from Scheme (`set-mode-line-slot`),
    /// e.g. "project" → "macros", "git" → "main". A `Slot` segment in
    /// `mode_line_format` looks up its value here; absent/empty = renders nothing.
    mode_line_slots: HashMap<String, SharedString>,
    /// The ordered mode-line segments, the Emacs `mode-line-format` analogue.
    /// Defined in Scheme (`scheme/modeline.scm`, via `set-mode-line-format`);
    /// seeded with [`default_mode_line_format`] so the bar works pre-Scheme.
    mode_line_format: Vec<MlSeg>,

    // --- Windows (split panes) & workspace tabs ---
    /// Ordered title-bar workspace tabs. The active slot (`active_workspace_idx`)
    /// is mirrored live in `panes`/`layout`/`selected_pane`/`last_pane`/`next_pane_id`;
    /// inactive slots store their saved pane layouts while switched away.
    workspace_tabs: Vec<WorkspaceTab>,
    /// Index into `workspace_tabs` of the currently displayed workspace.
    active_workspace_idx: usize,
    /// Most recently active local ([`WorkspaceHost::Local`]) workspace tab id,
    /// restored when switching back from a remote multiplexer host.
    last_local_workspace_id: Option<u64>,
    /// When `true`, `switch_to_visiting` stays in the current tab group rather
    /// than shifting to another tab group (set during background tab-group MCP
    /// mutations).
    suppress_tab_group_shift: bool,
    /// Monotonic id generator for workspace tabs.
    next_workspace_id: u64,
    /// All window panes (the selected one is the live view onto the buffer).
    panes: Vec<Pane>,
    /// The split layout tree over `panes`.
    layout: WindowLayout,
    /// The selected pane's id — where editing and the cursor live.
    selected_pane: usize,
    /// If set, this pane is zoomed to fill the entire frame of the active tab
    /// group while preserving the underlying split `layout` and `panes`.
    zoomed_pane: Option<usize>,
    /// The previously selected pane, for `C-w p`.
    last_pane: Option<usize>,
    /// Monotonic id source for new panes.
    next_pane_id: usize,
    /// Each pane's last painted screen bounds, for click-to-focus routing.
    pane_bounds: Vec<(usize, Bounds<Pixels>)>,
    /// Each pane card's full painted screen bounds (including header and
    /// borders), updated during paint for pane drag-and-drop hit testing.
    pane_card_bounds: std::rc::Rc<std::cell::RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// Painted window bounds of each pane header split button (`(pane_id, axis)`),
    /// used to anchor the hold-click new-buffer dropdown directly beneath the
    /// pressed button and distinguish release-on-trigger vs. off-menu release.
    split_button_bounds: SplitButtonBoundsMap,
    /// Split button currently pressed while waiting for the hold-click menu timer.
    split_hold_pending: Option<(usize, SplitAxis)>,
    /// Monotonic token cancelling stale split-button hold-click timers.
    split_hold_seq: u64,
    /// Pane whose buffer-title pill is currently hovered (swaps the tab icon
    /// to the 4-way move arrows icon and reveals the hover pill).
    hovered_pane_title: Option<usize>,
    /// Pane whose top header bar is currently hovered (reveals secondary
    /// split/zoom actions on unfocused or narrow split headers).
    hovered_pane_header: Option<usize>,
    /// Active (or pending) buffer-title drag to move and split onto another pane.
    pane_drag: Option<PaneDrag>,
    /// The completion popup's last painted geometry (selected pane only), for
    /// mapping a click to a candidate row. `None` when no popup is showing.
    completion_popup_hit: Option<PopupHit>,
    /// Fold chevron click regions from the last paint (selected pane only), for
    /// mapping a gutter click to the line whose fold should toggle.
    fold_hitboxes: Vec<FoldHitbox>,
    /// While dragging a split divider: the split node's path + axis.
    resizing: Option<ResizeDrag>,
    /// Live async child processes, by id (for stdin/kill).
    processes: HashMap<u64, ProcessHandle>,
    /// Live DAP sessions, by id (for dap-send / dap-kill). The transport
    /// (framing, adapter process/socket) lives in [`crate::dap::DapClient`];
    /// the protocol state machine lives in Scheme (dap.scm).
    dap_sessions: HashMap<u64, crate::dap::DapClient>,
    /// Cancel flags for in-flight HTTP streams, by id. `http-stream-cancel` flips
    /// the flag; the stream's reader thread checks it between lines and stops.
    http_streams: HashMap<u64, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Stop flags for running local HTTP servers, by bound port. `http-server-stop`
    /// flips the flag; the server's accept loop checks it each poll and exits.
    http_servers: HashMap<u16, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Command senders for live async sockets (`socket-connect-async`) and
    /// WebSockets (`ws-connect`), by id. Each worker thread owns its stream and
    /// drains this channel for outbound sends and a close request.
    async_sockets: HashMap<u64, std::sync::mpsc::Sender<::net::SockCmd>>,
    /// Live embedded terminals, by id. A `term-mode` buffer's name maps to one
    /// of these via [`Terminal::buffer_name`].
    terminals: HashMap<u64, Terminal>,
    /// Sender cloned into each terminal so its background event loop can wake the
    /// editor (redraw / title / exit). Drained by `terminal_task`.
    term_events_tx: futures::channel::mpsc::UnboundedSender<(u64, TermEvent)>,
    /// Keeps the terminal-event drain task alive.
    terminal_task: Option<Task<()>>,
    /// Active scrollback search state for a terminal pane (highlights & stepping).
    terminal_search: Option<terminal::TerminalSearchState>,
    /// Currently hovered hyperlink / URL / `file:line` target in a terminal pane.
    terminal_hover: Option<terminal::TerminalHoverLink>,
    /// Retired Kitty Graphics [`RenderImage`] handles from closed terminals,
    /// freed on the next paint pass via `window.drop_image`.
    retired_term_images: Vec<Arc<gpui::RenderImage>>,
    /// Full-sync LSP coalescing: an edit to a full-document-sync server records
    /// the active `(language, uri)` here instead of serializing and shipping the
    /// whole document on every keystroke. Flushed on a short debounce (so live
    /// diagnostics still update), before any outbound request, and before the
    /// active buffer is swapped out.
    lsp_fullsync_dirty: Option<(String, String)>,
    /// Wakes the debounce task when a full-sync edit marks the document dirty.
    lsp_flush_tx: futures::channel::mpsc::UnboundedSender<()>,
    /// Last painted geometry of each terminal pane, for mapping mouse positions
    /// to grid cells (set by `TerminalElement` each frame).
    terminal_geom: HashMap<u64, TermGeom>,
    /// Sub-line fractional wheel accumulator `(term_id, remaining_lines)` so
    /// trackpad / smooth-mouse scroll events accumulate smoothly into whole
    /// terminal rows instead of being rounded away.
    terminal_scroll_accum: Option<(u64, f32)>,
    /// One-shot idle-expiry timers per active AI agent terminal so the titlebar
    /// running dots clear automatically once PTY output goes quiet.
    terminal_activity_timers: HashMap<u64, gpui::Task<()>>,
    terminal_animation_timers: HashMap<u64, gpui::Task<()>>,
    /// The terminal id whose selection a drag is currently extending, if any.
    terminal_drag: Option<u64>,
    /// Press cell `(term_id, row, col)` for detecting click-without-drag on a
    /// shell prompt (`OSC 133;B` click-to-reposition cursor).
    terminal_click_origin: Option<(u64, usize, usize)>,
    /// Active mouse-tracked button press `(term_id, button)` for release/drag forwarding.
    terminal_mouse_button: Option<(u64, rustty::MouseButton)>,
    /// Last terminal that received a Mode 1004 focus-in notification (`CSI I`).
    last_focused_terminal: Option<u64>,
    /// Last dark/light theme polarity pushed to embedded terminals (`DECSET 2031`).
    last_terminal_is_dark: Option<bool>,
    /// Editor-wide hex buffer state: pane geometry for mouse hits, the drag
    /// in progress, and wheel scrolling (see [`hexbuf::HexUi`]).
    hex_ui: hexbuf::HexUi,
    /// Identities of files whose pending read should open as hex whatever
    /// they hold (`hex-find-file`).
    hex_forced: std::collections::HashSet<PathBuf>,
    /// Identities of files whose pending read should open in prose mode
    /// (`prose-find-file`).
    prose_forced: std::collections::HashSet<PathBuf>,
    /// Per-pane last painted geometry for prose buffers (mouse hits, visual
    /// wrapped-line up/down navigation, and smooth pixel scrolling).
    prose_geom: HashMap<usize, prosebuf::ProseGeom>,
    /// True while dragging a mouse selection inside a prose pane.
    prose_selecting: bool,
    /// True while the pointer hovers the ghost top formatting toolbar.
    prose_hover_toolbar: bool,
    /// Editor-wide grid state: settings, mouse and echo bookkeeping, the
    /// `ge` popup (see [`grid::GridUi`]).
    grid_ui: grid::GridUi,
    /// The interpreter for Scheme functions called from formulas, and its
    /// calls in flight (see [`grid::formula::GridFnState`]).
    grid_fns: grid::formula::GridFnState,
    /// The keyboard macro being recorded (`C-x (`), if any.
    macro_recording: Option<Vec<MacroEvent>>,
    /// The last completed keyboard macro, for replay (`C-x e`).
    last_macro: Vec<MacroEvent>,
    /// Cursor blink state (phase, timer token, window focus) — see [`BlinkState`].
    blink: BlinkState,

    /// Filesystem watching (auto-revert + dired-sidebar/dired live refresh) —
    /// see [`FsWatchState`].
    fs: FsWatchState,
    /// While `render-buffer` refreshes a special buffer that's shown in a
    /// *non-selected* pane (the dired-sidebar/dired view during an auto-refresh), the
    /// name of that inactive [`Document`] — so the icon/overlay commands in the
    /// same batch target it instead of the active buffer, and focus never moves.
    /// Resolved by name ([`Editor::redirect_index`]) so reshuffling `inactive`
    /// can't retarget it. Reset to `None` after each applied command batch.
    render_redirect: Option<String>,
    /// Set by a failed `GuardBufferUnchanged` (the buffer was edited after the
    /// script snapshotted it); `apply_script_outcome` drops the rest of that
    /// batch — its byte-offset decorations are stale. Reset around every batch.
    script_batch_stale: bool,
    /// `edit-file-text` reads awaiting their `set-file-text`, by file identity.
    file_edits: HashMap<PathBuf, buffers::FileEdit>,
    /// Guards `prepare_quit` so `kill-emacs-hook` runs at most once even when
    /// both `workspace::continue_app_quit` and `cx.on_app_quit` execute.
    quit_prepared: bool,
    /// Saved-name → actual-buffer-name mapping populated by
    /// `restore_terminal_buffers` and consumed by the immediately-following
    /// `set_window_layout` / `set_tab_group_layouts`.
    restored_terminal_names: HashMap<String, String>,
}

/// An open transient popup: a title and its `(key, label, command)` rows.
struct TransientState {
    title: String,
    columns: Vec<crate::script::TransientColumn>,
    /// When set, selecting a row does NOT auto-close the popup — the row's
    /// command decides (re-open to refresh, or `transient-quit` to dismiss). For
    /// menus where you set several options in a row (e.g. agent model + mode).
    sticky: bool,
}

/// One rendered transient row: the key to press and what it does.
pub struct TransientRow {
    pub key: String,
    pub label: String,
    /// The bare command name this row runs, for click-to-invoke.
    pub command: String,
}

/// A rendered transient column: an optional header and its rows.
pub struct TransientColumnView {
    pub title: Option<String>,
    pub rows: Vec<TransientRow>,
}

/// A render snapshot of the transient popup (one or more side-by-side columns).
pub struct TransientView {
    pub title: String,
    pub columns: Vec<TransientColumnView>,
}

pub use context_menu::{ContextMenuDot, ContextMenuRow, ContextMenuView};
pub use panes::SplitAxis;
type SplitButtonBoundsMap =
    std::rc::Rc<std::cell::RefCell<HashMap<(usize, SplitAxis), Bounds<Pixels>>>>;
pub(crate) use titlebar_menu::{
    BUFFER_SWITCHER_GROUP_GAP, BUFFER_SWITCHER_HEADER_HEIGHT, BUFFER_SWITCHER_ROW_HEIGHT,
    BUFFER_SWITCHER_SEARCH_HEIGHT, BufferSwitcherState, NEW_BUFFER_MENU_HOLD_DELAY,
    NewBufferMenuState, buffer_switcher_max_viewport_height,
};
pub use titlebar_menu::{
    BufferSwitcherHostStatus, BufferSwitcherView, NewBufferMenuAction, NewBufferMenuRow,
    NewBufferMenuTarget, NewBufferMenuView, TitlebarTab, TitlebarTabTarget,
};

/// A message from an async worker (HTTP stream, socket, …): one output line,
/// or the stream closing.
enum ProcMsg {
    Line(String),
    Exit,
}

/// A terminal pane's last painted geometry, for mapping a mouse position to a
/// grid cell. `origin` is the pane's top-left; `cell_w`/`cell_h` are one cell.
#[derive(Clone, Copy)]
struct TermGeom {
    origin: Point<Pixels>,
    cell_w: Pixels,
    cell_h: Pixels,
    cols: usize,
    rows: usize,
}

/// One step of a keyboard macro: a resolved command, or self-inserted text.
#[derive(Clone)]
enum MacroEvent {
    Command(String),
    /// A modal command run under a count (`3dd`), replayed with that count.
    Counted(String, usize),
    Text(String),
    /// A key token typed by `:normal` (`x`, `<Esc>`, `<CR>`, …).
    Key(String),
}

/// Merge runs of consecutive [`EditorCommand::Insert`] into a single insert.
/// Each applied insert triggers a tree-sitter reparse and an LSP incremental
/// change, so a script inserting one character at a time otherwise pays that
/// cost per character. Only strictly-adjacent inserts merge — any other command
/// is a barrier — and the merge is byte-for-byte equivalent to applying them in
/// sequence (each insert lands at point, which the previous one advanced).
fn coalesce_inserts(commands: Vec<EditorCommand>) -> Vec<EditorCommand> {
    let mut out: Vec<EditorCommand> = Vec::with_capacity(commands.len());
    for command in commands {
        match (out.last_mut(), command) {
            (Some(EditorCommand::Insert(prev)), EditorCommand::Insert(next)) => {
                prev.push_str(&next);
            }
            (_, command) => out.push(command),
        }
    }
    out
}

/// An in-progress divider drag: which split (by path from the layout root) and
/// its axis ([`SplitAxis::Vertical`] = the divider is horizontal / stacked
/// split).
/// Which host domain a [`WorkspaceTab`] belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceHost {
    /// Local workspace tab ("Default"). Only displays local buffers.
    Local,
    /// Dedicated remote workspace tab for `host_alias` when viewing a remote
    /// host outside a mirrored structured tab group (single-tab/single-pane
    /// host, legacy host without `tab_groups`, offline proxy, or an unattached
    /// remote buffer not shown in any structured remote tab group).
    RemoteHost(String),
    /// Materialized mirror of a specific structured tab group on `alias`.
    RemoteTabGroup { alias: String, group_id: u64 },
}

impl WorkspaceHost {
    pub(super) fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub(super) fn is_remote(&self) -> bool {
        !self.is_local()
    }

    pub(super) fn remote_alias(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::RemoteHost(alias) | Self::RemoteTabGroup { alias, .. } => Some(alias.as_str()),
        }
    }

    pub(super) fn remote_tab_group(&self) -> Option<(&str, u64)> {
        match self {
            Self::RemoteTabGroup { alias, group_id } => Some((alias.as_str(), *group_id)),
            _ => None,
        }
    }

    pub(super) fn matches_remote_group(&self, alias: &str, group_id: u64) -> bool {
        matches!(
            self,
            Self::RemoteTabGroup {
                alias: a,
                group_id: g,
            } if a == alias && *g == group_id
        )
    }
}

/// Saved layout snapshot for one title-bar workspace tab.
struct WorkspaceTab {
    id: u64,
    /// Host domain owning this workspace tab (local vs remote host/tab group).
    host: WorkspaceHost,
    panes: Vec<Pane>,
    layout: WindowLayout,
    selected_pane: usize,
    zoomed_pane: Option<usize>,
    last_pane: Option<usize>,
    next_pane_id: usize,
    winner: winner::Winner,
    /// Whether this workspace tab should remain visible in the title bar even
    /// when none of its panes show a `Primary` buffer (e.g. a user explicitly
    /// opened `*scratch*`, `*Help*`, or a mode-less special buffer in this tab
    /// group, as opposed to a tab falling back to `*scratch*` on `kill-buffer`).
    show_non_primary: bool,
}

#[derive(Clone)]
struct ResizeDrag {
    path: Vec<Child>,
    axis: SplitAxis,
}

/// Which edge of a target pane card a dragged buffer will split onto on drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropZone {
    Left,
    Right,
    Top,
    Bottom,
}

impl DropZone {
    pub(super) fn parse(side: &str) -> Option<Self> {
        match side.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            _ => None,
        }
    }
}

/// State of an in-progress drag initiated from a pane's buffer-title pill.
#[derive(Clone, Debug)]
pub(super) struct PaneDrag {
    pub(super) source_pane: usize,
    pub(super) origin: Point<Pixels>,
    pub(super) cursor: Point<Pixels>,
    /// Becomes `true` once the pointer moves past click slop.
    pub(super) active: bool,
    /// Target pane card and edge currently under the cursor, if any.
    pub(super) target: Option<(usize, DropZone)>,
}

/// One window pane: a view onto a buffer with its own point, scroll, and
/// per-pane recent-buffer history. The selected pane's buffer is the live
/// active buffer; other panes render from their buffer's inactive [`Document`].
/// This is the Emacs model — buffers are a shared pool, windows are views —
/// adapted to Macros' single-active-buffer editor: only the selected pane is
/// "live" (editable); switching panes (`other-window`) makes that pane's buffer
/// active.
#[derive(Clone)]
struct Pane {
    id: usize,
    buffer: String,
    /// Saved point/scroll, used while this pane isn't the selected one.
    point: usize,
    scroll: Pixels,
    /// Per-pane soft-wrap visual-row cache (depends on this pane's width).
    wrap: wrap::WrapCache,
    /// Buffers previously displayed in this pane (most recent at the back).
    history: Vec<String>,
    /// When `true`, this pane was just created by a split-and-open command
    /// (e.g. header split with `split-action = "term"`, `:new`,
    /// `open-file-other-window`) whose initial cloned buffer is a transient
    /// placeholder and should not be recorded in `history` when replaced.
    ephemeral_initial: bool,
}

impl Pane {
    fn new(id: usize, buffer: String, point: usize, scroll: Pixels) -> Self {
        Self {
            id,
            buffer,
            point,
            scroll,
            wrap: wrap::WrapCache::default(),
            history: Vec::new(),
            ephemeral_initial: false,
        }
    }

    /// Transition this pane to display `next`, recording its previous buffer in
    /// `history` unless this is a no-op or replaces a transient split seed.
    fn show_buffer(&mut self, next: String) {
        if self.buffer == next {
            self.ephemeral_initial = false;
            return;
        }
        let prev = std::mem::replace(&mut self.buffer, next);
        if self.ephemeral_initial {
            self.ephemeral_initial = false;
        } else if !prev.is_empty() {
            self.history.retain(|b| b != &prev);
            self.history.push(prev);
        }
        let current = &self.buffer;
        self.history.retain(|b| b != current);
    }

    /// Rename every reference to `old` (current buffer and history) to `new`,
    /// preserving most-recent ordering and removing duplicates.
    fn rename_buffer(&mut self, old: &str, new: &str) {
        if self.buffer == old {
            self.buffer = new.to_string();
        }
        for entry in &mut self.history {
            if entry == old {
                *entry = new.to_string();
            }
        }
        let current = self.buffer.clone();
        let mut deduped = Vec::with_capacity(self.history.len());
        for entry in self.history.drain(..).rev() {
            if entry != current && !deduped.contains(&entry) {
                deduped.push(entry);
            }
        }
        deduped.reverse();
        self.history = deduped;
    }

    /// Remove `name` from this pane's history.
    fn forget_history(&mut self, name: &str) {
        self.history.retain(|b| b != name);
    }
}

/// Parse a yasnippet template into its plain text plus its tab-stop fields as
/// `(field_number, byte_offset_in_text, placeholder_len)`. Supports `$1`/`$2`/…,
/// `$0` (final stop), and `${1:default}` (placeholder text). Fields are returned
/// in tab order: ascending number, with `$0` last. An unrecognized `$` is kept
/// literally.
fn parse_snippet(template: &str) -> (String, Vec<(u32, usize, usize)>) {
    let mut text = String::new();
    let mut fields: Vec<(u32, usize, usize)> = Vec::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            text.push(c);
            continue;
        }
        match chars.peek() {
            Some('{') => {
                chars.next();
                let mut num = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    num.push(*d);
                    chars.next();
                }
                let mut default = String::new();
                if chars.peek() == Some(&':') {
                    chars.next();
                    while let Some(&d) = chars.peek() {
                        chars.next();
                        if d == '}' {
                            break;
                        }
                        default.push(d);
                    }
                } else if chars.peek() == Some(&'}') {
                    chars.next();
                }
                if let Ok(n) = num.parse::<u32>() {
                    fields.push((n, text.len(), default.len()));
                    text.push_str(&default);
                }
            }
            Some(d) if d.is_ascii_digit() => {
                let mut num = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    num.push(*d);
                    chars.next();
                }
                if let Ok(n) = num.parse::<u32>() {
                    fields.push((n, text.len(), 0));
                }
            }
            _ => text.push('$'),
        }
    }
    fields.sort_by_key(|&(n, _, _)| if n == 0 { u32::MAX } else { n });
    (text, fields)
}

/// The single string a Scheme ANVIL callback receives. An error leads with
/// `error: ` (so a callback can test the prefix) followed by any captured
/// output; a value follows its output, matching a transcript.
fn anvil_callback_payload(
    result: Result<Option<String>, String>,
    output: Option<String>,
) -> String {
    let output = output
        .as_deref()
        .map(|o| o.trim_end_matches('\n'))
        .filter(|o| !o.is_empty())
        .map(str::to_string);
    match (result, output) {
        (Err(error), Some(out)) => format!("error: {error}\n{out}"),
        (Err(error), None) => format!("error: {error}"),
        (Ok(Some(value)), Some(out)) => format!("{out}\n{value}"),
        (Ok(None), Some(out)) => out,
        (Ok(value), None) => value.unwrap_or_default(),
    }
}

/// Largest buffer (bytes) the reader-aware Lisp bracket match parses whole.
const LISP_MATCH_LIMIT: usize = 1024 * 1024;

/// The closing partner for an opening delimiter, if `c` opens a pair.
fn open_delim_partner(c: char) -> Option<&'static str> {
    match c {
        '(' => Some(")"),
        '[' => Some("]"),
        '{' => Some("}"),
        '"' => Some("\""),
        '\'' => Some("'"),
        '`' => Some("`"),
        _ => None,
    }
}

/// Whether `c` is a closing delimiter electric-pair may "type over".
fn is_close_delim(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')
}

/// Byte range [start,end) spanning lines [s,e) of `buf` (end-exclusive line
/// indices; `e` past the last line clamps to end-of-buffer). The byte start of
/// line `e` is just past line `e-1`'s break, so the range includes that break.
fn line_span(buf: &Buffer, s: usize, e: usize) -> (usize, usize) {
    let lc = buf.line_count();
    let sb = if s >= lc {
        buf.len()
    } else {
        buf.line(s).0.start
    };
    let eb = if e >= lc {
        buf.len()
    } else {
        buf.line(e).0.start
    };
    (sb, eb)
}

/// State for the floating completion popup: the full candidate set, where the
/// completed word starts, and which (filtered) row is selected. The visible set
/// is `items` filtered by the live prefix `buffer[anchor..point]`.
struct CompletionPopup {
    items: Vec<CompletionItem>,
    anchor: usize,
    selected: usize,
}

/// One rendered completion row: the label plus the optional signature/kind the
/// element shows according to the Scheme `completion-show-*` options.
pub struct CompletionRow {
    pub label: String,
    pub detail: Option<String>,
    pub kind: Option<String>,
}

/// A render snapshot of the completion popup: the visible rows, which one is
/// selected, and the selected item's documentation (resolved lazily).
pub struct CompletionView {
    pub items: Vec<CompletionRow>,
    pub selected: usize,
    pub doc: Option<String>,
}

/// The painted completion popup's clickable geometry, reported back from the
/// element each frame so `on_mouse_down` can hit-test a click to a row.
#[derive(Clone, Copy)]
pub struct PopupHit {
    /// The rows region in window coordinates (excludes the doc side-panel).
    pub bounds: Bounds<Pixels>,
    /// Height of one row.
    pub row_height: Pixels,
    /// Filtered-item index of the first visible row.
    pub start: usize,
    /// Number of visible rows.
    pub rows: usize,
}

/// A painted fold chevron's clickable region, reported by the element each frame
/// so `on_mouse_down` can route a gutter click to `(fold-toggle-at-line line)`.
#[derive(Clone, Copy)]
pub struct FoldHitbox {
    /// The chevron's bounds in window coordinates.
    pub bounds: Bounds<Pixels>,
    /// The buffer line the chevron sits on.
    pub line: usize,
}

/// A counted Scheme command mid-repetition (`3w` under Helix, `3dw`, …). Each
/// run is dispatched only after the previous one's commands have applied, so it
/// reads a fresh snapshot — dispatching all N up front would hand every run the
/// same stale pre-command snapshot and the command would act once.
struct CountRepeat {
    /// The expr wrapped with a trailing `(count-repeat-step)`.
    source: String,
    total: usize,
    done: usize,
    /// Undo-tree state when the chain began, so the runs squash into one undo.
    undo_base: UndoBase,
}

/// Where the undo tree stood before a multi-run command, for
/// [`Editor::squash_undo_since`].
#[derive(Clone)]
struct UndoBase {
    buffer: String,
    len: usize,
    current: usize,
    /// A grid buffer's undo depth then (its history is separate from the
    /// text undo tree); `(undo-amalgamate-end)` folds the grid steps since.
    grid: Option<usize>,
}

/// Evil (modal editing) state. `Normal`/`Visual` intercept plain keys as
/// commands; `Insert` is ordinary self-inserting editing; `Disabled` is plain
/// Emacs behaviour.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EvilState {
    Disabled,
    Normal,
    Insert,
    Visual,
    /// Vim line-wise Visual (`V`): the selection is always rounded out to whole
    /// lines (see [`Editor::visual_region`]).
    VisualLine,
    /// Vim block-wise Visual (`C-v`): a rectangular selection between the two
    /// corners `selected_range.start`/`.end` (see [`Editor::visual_block_rect`]).
    VisualBlock,
}

impl EvilState {
    /// The state's name as Scheme's `(evil-state)` reports it (`""` when
    /// modal editing is off).
    fn as_str(self) -> &'static str {
        match self {
            EvilState::Disabled => "",
            EvilState::Normal => "normal",
            EvilState::Insert => "insert",
            EvilState::Visual => "visual",
            EvilState::VisualLine => "visual-line",
            EvilState::VisualBlock => "visual-block",
        }
    }
}

/// A single running language server and the per-server state we track for it.
struct LspServer {
    /// Both backends are boxed: an `LspClient` holds a subprocess handle +
    /// channels, and a `SteelLsp` embeds a whole Steel engine.
    client: Box<dyn LanguageServer>,
    /// True once the `initialize` response has arrived.
    ready: bool,
    /// What the server advertised in its `initialize` result (defaults until
    /// then).
    caps: lsp::ServerCapabilities,
    /// The process is gone (stdout closed). Kept in the map — not ready, no
    /// open documents — until the next `maybe_start_lsp` / `lsp-restart`
    /// replaces it with a fresh spawn.
    exited: bool,
    /// URIs we've sent `didOpen` for to this server.
    open: HashSet<String>,
    versions: HashMap<String, i32>,
    /// The in-flight completion request, if any.
    pending_completion: Option<PendingCompletion>,
    /// In-flight non-completion requests (definition, references, rename, …),
    /// keyed by request id so the response can be routed to the right handler,
    /// with the document each was issued against.
    pending: HashMap<i64, (PendingRequest, RequestTarget)>,
    /// Cached semantic tokens per URI, for deltas.
    semantic_state: HashMap<String, SemanticCache>,
    /// The reader task forwarding this server's messages; dropped on removal.
    _task: Task<()>,
}

/// An in-flight completion request: its id, and the word range being
/// completed (the popup anchor and live filter prefix).
struct PendingCompletion {
    id: i64,
    range: Range<usize>,
}

/// A document's last semantic-tokens result, kept so a
/// `semanticTokens/full/delta` reply can be spliced onto it.
struct SemanticCache {
    /// The `resultId` to send as `previousResultId`, if the server gave one.
    result_id: Option<String>,
    /// The packed token data (groups of five integers).
    data: Vec<i64>,
}

/// The document an LSP request was issued against: its URI plus the buffer's
/// edit tick at send time ([`Buffer::tick`] — a document version that, unlike
/// the LSP one, also covers edits still waiting in the full-sync debounce).
/// Responses that edit or decorate a buffer resolve their target through this
/// rather than "whatever is active now", and drop themselves when the text has
/// changed since (their positions would be stale).
#[derive(Clone, Debug)]
struct RequestTarget {
    uri: String,
    tick: u64,
}

/// What a pending LSP request was for — picked up in `on_lsp_message` to route
/// the response to the right handler.
#[derive(Clone, Debug)]
enum PendingRequest {
    /// A Scheme-initiated request: deliver the raw result JSON to the named
    /// Steel callback. This is the generic bridge powering `(lsp-request …)`.
    Script(String),
    /// Go to a location: definition / declaration / type-definition /
    /// implementation. The label is shown if the result is a list.
    Goto(&'static str),
    /// A list of references / document highlights → the `*lsp-xref*` buffer.
    References,
    /// Document symbols → the `*lsp-symbols*` buffer.
    DocumentSymbols,
    /// Workspace symbols → the `*lsp-symbols*` buffer.
    WorkspaceSymbols,
    /// Hover → echo area (minibuffer).
    Hover,
    /// Signature help → echo.
    SignatureHelp,
    /// Rename → apply the resulting workspace edit.
    Rename,
    /// Formatting → apply the resulting text edits to the requesting buffer.
    /// `save` is the `formatting_for_save` token when this is format-on-save.
    Format { save: Option<u64> },
    /// Code actions → the `*lsp-actions*` buffer.
    CodeAction,
    /// Code actions requested for the open right-click context menu (`seq`
    /// matches `ContextMenuState::seq`).
    ContextMenuCodeAction { seq: u64 },
    /// `codeAction/resolve` result → apply the now-complete action (or, if the
    /// server returns nothing usable, the original one as-is).
    ResolveCodeAction(Box<lsp::CodeAction>),
    /// `prepareCallHierarchy` done → send the incoming/outgoing-calls request
    /// in that direction. The prepared item is echoed back verbatim.
    CallHierarchyPrepare(lsp::CallDirection),
    /// `incomingCalls`/`outgoingCalls` result → the `*lsp-xref*` buffer.
    CallHierarchyCalls(lsp::CallDirection),
    /// A semantic-tokens result (full / range / delta) → decode + deliver
    /// records to the named Steel callback.
    SemanticTokens {
        callback: String,
        kind: SemanticKind,
    },
    /// `prepareRename` result → open the rename prompt (or reject the position).
    PrepareRename,
    /// A `completionItem/resolve` result for the item with this label → fill in
    /// its documentation / auto-import edits.
    ResolveCompletion(String),
    /// `textDocument/codeLens` result → resolve + render the lenses.
    CodeLens,
    /// A `codeLens/resolve` result for the lens at this (line, character).
    ResolveCodeLens(usize, usize),
}

/// Which semantic-tokens request a [`PendingRequest::SemanticTokens`] is for.
#[derive(Clone, Copy, Debug)]
enum SemanticKind {
    /// `semanticTokens/full` — caches the resultId + data for later deltas.
    Full,
    /// `semanticTokens/range` — the viewport window; one-shot, no caching.
    Range,
    /// `semanticTokens/full/delta` — merge edits into the cached data.
    Delta,
}

impl Editor {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Keymaps are populated from Scheme at startup; the modes just need to
        // exist. `steel-mode` (the major mode) declares the highlighting
        // language and stacks on the always-present `fundamental` base.
        let modes = scheme_mode_stack(false);

        // The active highlighter follows the active mode's language.
        let highlighter = modes.active_language().and_then(Highlighter::for_language);

        // *scratch* defaults to Org mode (see org.scm), so the greeting uses Org
        // comment syntax (`#`) rather than Steel's `;;`.
        let welcome = "# Macros — the Emacs you know, with a modern engine\n\
                       # This buffer is for notes you don't want to save, in Org mode.\n\
                       # Movement: C-f/C-b/C-n/C-p, C-a/C-e, M-f/M-b\n\
                       # Kill/yank: C-k, C-w, M-w, C-y; mark: C-Space; undo: C-/\n\n";

        let remote_scope = crate::remote::RemoteScope::new();
        let (script, mut script_outcomes) = ScriptEngine::new_with_remote_scope(remote_scope);
        let (anvil, mut anvil_outcomes) = AnvilEngine::new();
        let (term_events_tx, mut term_events_rx) =
            futures::channel::mpsc::unbounded::<(u64, TermEvent)>();
        let (lsp_flush_tx, mut lsp_flush_rx) = futures::channel::mpsc::unbounded::<()>();

        // Filesystem watcher: the debouncer runs its own thread and hands us a
        // coalesced batch of changed paths, which we forward (deduped) onto the
        // foreground drain task below. Watches are added lazily by
        // `reconcile_watches`; if the platform watcher won't start we keep `None`
        // and the auto-revert / live-refresh features simply no-op.
        let (fs_tx, mut fs_rx) = futures::channel::mpsc::unbounded::<Vec<PathBuf>>();
        let fs_debouncer = new_fs_debouncer(fs_tx);
        let fs_watcher_started = fs_debouncer.is_some();

        let mut editor = Self {
            active: Document {
                highlighter,
                ..blank_document("*scratch*".to_string(), None, welcome, modes)
            },
            focus_handle: cx.focus_handle(),
            remote_scope,
            script,
            script_task: None,
            anvil,
            anvil_task: None,
            lisp_indent_rules: LispIndentRules::new(),
            anvil_history: Vec::new(),
            anvil_history_pos: None,
            anvil_eldoc_last: None,
            keymap: Keymap::default(),
            status: "Macros ready".into(),
            is_selecting: false,
            special_click: None,
            special_select: None,
            messages: BoundedRing::new(MESSAGES_CAP),
            echo_count: 0,
            mcp: None,
            mcp_reconcile_deferred: false,
            mcp_reconcile_pending: false,
            multiplexer_host: None,
            multiplexer_clients: multiplexer_client::MultiplexerClientManager::default(),
            window_handle: None,
            mcp_log: BoundedRing::new(mcp::MCP_LOG_CAP),
            lsp_log: BoundedRing::new(lsp_methods::LSP_LOG_CAP),
            hover_message: None,
            electric_pair: false,
            snippet_fields: Vec::new(),
            snippet_index: 0,
            avy_hints: Vec::new(),
            extra_cursors: Vec::new(),
            modal_helix: false,
            hooks: HashMap::new(),
            mode_registry: ModeRegistry::default(),
            globalized_minors: Vec::new(),
            auto_modes: Vec::new(),
            last_hook_line: None,
            capf_functions: Vec::new(),
            kill_ring: Vec::new(),
            kill_index: 0,
            last_yank: None,
            last_was_yank: false,
            undo_grouping: UndoGrouping::default(),
            pending_keys: Vec::new(),
            minibuffer: None,
            completing_candidates: Vec::new(),
            minibuffer_history: MinibufferHistory::default(),
            mb_dynamic: None,
            uarg: UargState::default(),
            emacs: Default::default(),
            modal_count: None,
            autoscroll: AutoscrollState {
                active: false,
                dy: 0.0,
                pos: point(px(0.), px(0.)),
            },
            cursor_follow_pending: false,
            scroll_pinned_bottom: false,
            h_scroll_offset: px(0.),
            viewport_width: px(0.),
            char_width: px(8.),
            last_viewport_cells: (0, 0),
            word_wrap: true,
            scroll_margin: 0,
            hscroll_margin: 1,
            tab_width: 4,
            completion_case_insensitive: false,
            completion_fuzzy: false,
            lines: Vec::new(),
            last_bounds: None,
            line_height: px(0.),
            viewport_height: px(0.),
            pending_grammar_installs: VecDeque::new(),
            process_cwd: startup_directory(
                std::env::current_dir().ok(),
                crate::runtime::home_dir(),
            ),
            pending_opens: HashSet::new(),
            pending_file_explorer: Vec::new(),
            inactive: Vec::new(),
            lsp_commands: HashMap::new(),
            lsp_init_options: HashMap::new(),
            lsp_settings: HashMap::new(),
            extensions: HashMap::new(),
            language_ids: HashMap::new(),
            servers: HashMap::new(),
            diagnostics: HashMap::new(),
            xref_targets: Vec::new(),
            xref_marker_stack: Vec::new(),
            code_actions: Vec::new(),
            code_actions_source: None,
            lsp_format_on_save: HashSet::new(),
            formatting_for_save: HashMap::new(),
            format_save_seq: 0,
            lsp_progress: Vec::new(),
            completion_range: None,
            completion_popup: None,
            completion_auto_pending: false,
            completion_stamp: None,
            helm: None,
            helm_query_counter: 0,
            evil: EvilState::Disabled,
            evil_replace_pending: false,
            evil_replace_count: 1,
            vim: vim::VimState::default(),
            prefix_count: 0,
            rect_mark: false,
            count_aware: HashSet::new(),
            count_repeat: None,
            kill_append: false,
            kill_appended: false,
            read_char_pending: None,
            read_key_pending: None,
            undo_amalgamate: None,
            config_pending: true,
            evaluating_user_config: false,
            search_query: None,
            search_regex: std::cell::RefCell::new(None),
            evil_search_forward: true,
            evil_yank_linewise: false,
            isearch: None,
            last_isearch: None,
            session: session::SessionRings::default(),
            winner: winner::Winner::default(),
            recenter_cycle: 0,
            recenter_point: usize::MAX,
            image_cache: HashMap::new(),
            image_loading: HashSet::new(),
            image_failed: HashMap::new(),
            transient: None,
            context_menu: None,
            context_menu_seq: 0,
            buffer_switcher: BufferSwitcherState::default(),
            new_buffer_menu: NewBufferMenuState::default(),
            buffer_switcher_max_viewport_height: std::cell::Cell::new(
                titlebar_menu::BUFFER_SWITCHER_MAX_HEIGHT,
            ),
            mode_line_slots: HashMap::new(),
            mode_line_format: default_mode_line_format(),
            workspace_tabs: vec![WorkspaceTab {
                id: 1,
                host: WorkspaceHost::Local,
                panes: Vec::new(),
                layout: WindowLayout::Leaf(0),
                selected_pane: 0,
                zoomed_pane: None,
                last_pane: None,
                next_pane_id: 1,
                winner: winner::Winner::default(),
                show_non_primary: false,
            }],
            active_workspace_idx: 0,
            last_local_workspace_id: Some(1),
            suppress_tab_group_shift: false,
            next_workspace_id: 2,
            panes: vec![Pane::new(0, "*scratch*".to_string(), 0, px(0.))],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            pane_bounds: Vec::new(),
            pane_card_bounds: std::rc::Rc::new(std::cell::RefCell::new(HashMap::new())),
            split_button_bounds: std::rc::Rc::new(std::cell::RefCell::new(HashMap::new())),
            split_hold_pending: None,
            split_hold_seq: 0,
            hovered_pane_title: None,
            hovered_pane_header: None,
            pane_drag: None,
            completion_popup_hit: None,
            fold_hitboxes: Vec::new(),
            resizing: None,
            processes: HashMap::new(),
            async_sockets: HashMap::new(),
            dap_sessions: HashMap::new(),
            http_streams: HashMap::new(),
            http_servers: HashMap::new(),
            terminals: HashMap::new(),
            term_events_tx,
            lsp_fullsync_dirty: None,
            lsp_flush_tx,
            terminal_task: None,
            terminal_search: None,
            terminal_hover: None,
            retired_term_images: Vec::new(),
            terminal_geom: HashMap::new(),
            terminal_scroll_accum: None,
            terminal_activity_timers: HashMap::new(),
            terminal_animation_timers: HashMap::new(),
            terminal_drag: None,
            terminal_click_origin: None,
            terminal_mouse_button: None,
            last_focused_terminal: None,
            last_terminal_is_dark: None,
            hex_ui: Default::default(),
            hex_forced: Default::default(),
            prose_forced: Default::default(),
            prose_geom: HashMap::new(),
            prose_selecting: false,
            prose_hover_toolbar: false,
            grid_ui: Default::default(),
            grid_fns: Default::default(),
            macro_recording: None,
            last_macro: Vec::new(),
            blink: BlinkState {
                visible: true,
                token: 0,
                window_active: true,
                observer: None,
            },
            fs: FsWatchState {
                debouncer: fs_debouncer,
                task: None,
                watched: HashSet::new(),
                owners: HashMap::new(),
                dirs: HashSet::new(),
                tree_owners: HashMap::new(),
                trees: HashSet::new(),
                watched_recursive: HashSet::new(),
            },
            render_redirect: None,
            script_batch_stale: false,
            file_edits: HashMap::new(),
            quit_prepared: false,
            restored_terminal_names: HashMap::new(),
        };
        // Drain async script outcomes from the engine thread onto the foreground.
        editor.script_task = Some(cx.spawn(async move |this, cx| {
            while let Some(outcome) = script_outcomes.next().await {
                if this
                    .update(cx, |editor, cx| editor.apply_script_outcome(outcome, cx))
                    .is_err()
                {
                    break; // editor dropped
                }
            }
        }));
        // Drain debounced filesystem-change batches onto the foreground: revert
        // unmodified buffers whose file changed, and fire `directory-changed-hook`
        // for watched dirs (dired-sidebar / dired refresh). Only spawned when the
        // watcher actually started — with no watcher the channel is already
        // closed, and a drain task would be dead weight.
        if fs_watcher_started {
            editor.fs.task = Some(cx.spawn(async move |this, cx| {
                while let Some(paths) = fs_rx.next().await {
                    if this
                        .update(cx, |editor, cx| editor.on_fs_events(paths, cx))
                        .is_err()
                    {
                        break; // editor dropped
                    }
                }
            }));
        }
        // Drain ANVIL REPL results from its engine thread onto the foreground.
        editor.anvil_task = Some(cx.spawn(async move |this, cx| {
            while let Some(outcome) = anvil_outcomes.next().await {
                if this
                    .update(cx, |editor, cx| editor.apply_anvil_outcome(outcome, cx))
                    .is_err()
                {
                    break; // editor dropped
                }
            }
        }));
        // Coalesce full-sync LSP did_change: when a burst of edits wakes us, wait
        // for typing to settle, then send the whole document once.
        cx.spawn(async move |this, cx| {
            while lsp_flush_rx.next().await.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                // Swallow signals that arrived during the debounce window — the
                // single flush below already covers them.
                while lsp_flush_rx.try_recv().is_ok() {}
                if this
                    .update(cx, |editor, _| editor.flush_lsp_fullsync())
                    .is_err()
                {
                    break; // editor dropped
                }
            }
        })
        .detach();
        // Remote-file status ("Connecting to host…", a failed background
        // listing) from whichever thread runs the ssh, into the echo area.
        let mut remote_status = crate::remote::subscribe(remote_scope);
        cx.spawn(async move |this, cx| {
            while let Some(line) = remote_status.next().await {
                if this.update(cx, |editor, cx| editor.echo(line, cx)).is_err() {
                    break; // editor dropped
                }
            }
        })
        .detach();
        // Drain terminal events (redraw / title / exit) from the rustty
        // sessions onto the foreground, coalescing bursts of `Wakeup` events
        // so high-throughput stdout streaming doesn't starve UI input/scroll.
        editor.terminal_task = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = term_events_rx.next().await {
                let mut batch = vec![first];
                while batch.len() < 256 {
                    match term_events_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let collapsed = terminal::coalesce_term_events(batch);
                if this
                    .update(cx, |editor, cx| {
                        for (id, event) in collapsed {
                            editor.on_terminal_event(id, event, cx);
                        }
                    })
                    .is_err()
                {
                    break; // editor dropped
                }
            }
        }));
        // Quitting takes make-process children (own process groups, so no
        // terminal SIGHUP reaches them) and embedded terminals down with us.
        // Run `prepare_quit` first (idempotent) so OS-initiated quits such as
        // macOS Dock → Quit or Cmd+Tab → Q still persist session state while
        // terminals are alive.
        cx.on_app_quit(|editor, cx| {
            editor.prepare_quit(cx);
            editor.shutdown_processes();
            // Dropping a DAP client kills its adapter's process group / socket,
            // so no adapter or debuggee outlives the editor.
            editor.dap_sessions.clear();
            async {}
        })
        .detach();
        editor.parse_full();
        editor.sync_buffers();
        editor.sync_file_options(cx);
        // Start the cursor-blink loop now, so the cursor blinks from the first
        // frame (not only after the first keystroke). No-op when blinking is off.
        editor.schedule_blink(cx);
        editor
    }

    /// Drain any native file explorer commands queued by Scheme.
    pub(crate) fn take_file_explorer_commands(
        &mut self,
    ) -> Vec<crate::workspace::FileExplorerCommand> {
        std::mem::take(&mut self.pending_file_explorer)
    }

    /// Path of the active buffer if it visits a local file.
    pub(crate) fn active_file_path(&self) -> Option<PathBuf> {
        self.active.path.clone()
    }

    /// Active tab group's local directory for the native file explorer, along
    /// with whether it came from a live terminal (`true`). Matches tab-group
    /// terminal directory resolution: checks the focused buffer first, then
    /// sibling panes in the active tab group, falling back to `process_cwd`.
    pub(crate) fn active_explorer_directory_source(&self) -> (PathBuf, bool) {
        self.active_tab_group_directory_source()
            .unwrap_or_else(|| (PathBuf::from(&self.process_cwd), false))
    }

    #[cfg(test)]
    pub(crate) fn insert_terminal_for_test(
        &mut self,
        id: u64,
        term: crate::terminal::Terminal,
        name: &str,
    ) {
        self.terminals.insert(id, term);
        self.switch_to_doc(make_special_document(name.to_string(), "term", ""));
    }

    #[cfg(test)]
    pub(crate) fn split_empty_pane_for_test(&mut self, cx: &mut Context<Self>) {
        self.new_window_buffer(panes::SplitAxis::Horizontal, cx);
    }

    /// Open a file chosen in a file explorer (native file tree, `dired-sidebar`,
    /// or flat `*dired*`) as a primary buffer in a new tab group of its own.
    ///
    /// - When `split_right` is `true` (explicit "Open in Split Right" in the
    ///   native file explorer), opens the file in a new horizontal split pane
    ///   to the right inside the current tab group instead.
    /// - When `split_right` is `false` (ordinary open):
    ///   - If the file is already displayed in a pane of the current tab group
    ///     or another tab group, focuses that existing pane/tab group rather
    ///     than creating duplicate tab groups (also keeping double-clicks
    ///     idempotent).
    ///   - If the file is already being read asynchronously, waits for the
    ///     in-flight open instead of spawning an empty extra tab group.
    ///   - Otherwise opens the file in a fresh local workspace tab group of its
    ///     own (reusing the current tab group in place only when it holds a
    ///     sole untouched empty `[No Name]` buffer or non-visible placeholder).
    pub(crate) fn open_file_from_explorer(
        &mut self,
        path: &str,
        split_right: bool,
        cx: &mut Context<Self>,
    ) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let expanded = PathBuf::from(expand_path(trimmed));
        if expanded.as_os_str().is_empty() {
            return;
        }
        let canonical = crate::remote::canonical(&expanded).unwrap_or(expanded);
        let is_local_path = crate::remote::parse_path(&canonical).is_none();
        let identity = buffers::file_identity(&canonical);

        let is_sidebar_pane = |ed: &Self, id: usize| -> bool {
            ed.pane(id)
                .and_then(|p| ed.doc(&p.buffer))
                .is_some_and(panes::is_dired_file_tree_doc)
        };

        if split_right {
            // Explicit "Open in Split Right": open in a right split of the
            // current local tab group.
            if is_local_path && self.active_workspace_host().is_remote() {
                self.ensure_local_workspace(cx);
            }
            if is_sidebar_pane(self, self.selected_pane) {
                let leaves = self.layout.leaves();
                if let Some(editing_pane) = self
                    .last_pane
                    .filter(|&id| {
                        id != self.selected_pane
                            && leaves.contains(&id)
                            && !is_sidebar_pane(self, id)
                    })
                    .or_else(|| {
                        leaves
                            .iter()
                            .copied()
                            .find(|&id| id != self.selected_pane && !is_sidebar_pane(self, id))
                    })
                {
                    self.select_pane(editing_pane, cx);
                }
            }
            let new_id = self.next_pane_id;
            self.split_window_ratio_local(panes::SplitAxis::Horizontal, 0.5, cx);
            self.mark_pane_ephemeral(new_id);
            self.select_pane(new_id, cx);
            let target = self
                .active_workspace_host()
                .is_local()
                .then(|| self.active_tab_group_id().map(|id| (id, new_id)))
                .flatten();
            self.find_file_in_target_pane(trimmed, target, cx);
            return;
        }

        // Ordinary open: if the file is already displayed in a non-sidebar pane
        // of the current tab group, focus it instead of creating a duplicate tab group.
        if let Some(pane_id) = self.pane_visiting_in_current_tab_group(&identity, false) {
            let already_selected = pane_id == self.selected_pane;
            if !already_selected {
                self.select_pane(pane_id, cx);
            }
            self.clear_pane_ephemeral(pane_id);
            self.clear_non_primary_if_active_primary();
            let msg = if already_selected {
                format!("Already in {}", self.active.name)
            } else {
                format!("Switched to {}", self.active.name)
            };
            self.echo(msg, cx);
            cx.notify();
            return;
        }

        // If the file is already open in another tab group (or as an unattached
        // single-workspace primary buffer that promotes to its own tab group),
        // switch directly to that tab group.
        if let Some(existing_name) = self
            .inactive
            .iter()
            .find(|doc| {
                doc.path
                    .as_deref()
                    .is_some_and(|p| buffers::file_identity(p) == identity)
            })
            .map(|doc| doc.name.clone())
        {
            if self.is_single_pane_single_local_ws() {
                self.promote_single_workspace_primary_buffers_to_tab_groups(None);
            }
            if self.switch_to_other_tab_group_for_buffer(&existing_name, true, cx) {
                self.clear_non_primary_if_active_primary();
                self.echo(format!("Switched to {}", self.active.name), cx);
                return;
            }
        }

        // Avoid creating an empty extra tab group if an async open for this
        // exact file is already in flight (e.g. a fast double-click).
        if self.pending_opens.contains(&identity) {
            return;
        }

        // Open in a new workspace tab group of its own (reusing the active tab
        // group in place only when it is a sole untouched empty `[No Name]`
        // placeholder; `prepare_new_workspace_tab` already reuses `*welcome*`
        // / non-visible special-only tab groups in place).
        let reuse_sole_empty_no_name = self.active_workspace_host().is_local()
            && self.panes.len() == 1
            && Self::is_untouched_empty_no_name(&self.active);
        if !reuse_sole_empty_no_name {
            self.prepare_new_workspace_tab();
            self.sync_tab_groups();
            cx.notify();
        }

        let target = self
            .active_workspace_host()
            .is_local()
            .then(|| {
                self.active_tab_group_id()
                    .map(|id| (id, self.selected_pane))
            })
            .flatten();
        self.find_file_in_target_pane(trimmed, target, cx);
    }

    /// Update open buffers and LSP handles after the explorer renames a path.
    pub(crate) fn retarget_moved_path_from_explorer(
        &mut self,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) {
        self.retarget_file_buffers(old, new, cx);
    }

    /// Highest diagnostic severity (`1` = Error, `2` = Warning) per file path
    /// and rolled up onto every ancestor folder up to `root`.
    pub(crate) fn file_diagnostic_severities(&self, root: &Path) -> HashMap<PathBuf, u8> {
        let mut out: HashMap<PathBuf, u8> = HashMap::new();
        for (uri, diags) in &self.diagnostics {
            let mut sev: Option<u8> = None;
            for d in diags {
                let s = match d.severity {
                    lsp::Severity::Error => 1,
                    lsp::Severity::Warning => 2,
                    _ => continue,
                };
                sev = Some(sev.map_or(s, |prev| prev.min(s)));
            }
            let Some(sev) = sev else {
                continue;
            };
            let raw_path = PathBuf::from(crate::lsp::uri_to_path(uri));
            let canonical = std::fs::canonicalize(&raw_path).unwrap_or(raw_path);
            out.entry(canonical.clone())
                .and_modify(|prev| *prev = (*prev).min(sev))
                .or_insert(sev);
            let mut anc = canonical.parent();
            while let Some(dir) = anc {
                out.entry(dir.to_path_buf())
                    .and_modify(|prev| *prev = (*prev).min(sev))
                    .or_insert(sev);
                if dir == root {
                    break;
                }
                anc = dir.parent();
            }
        }
        out
    }

    /// Apply what a dispatched script sent back: commands + echo, or refreshed
    /// dynamic Helm candidates.
    fn apply_script_outcome(&mut self, outcome: ScriptOutcome, cx: &mut Context<Self>) {
        match outcome {
            ScriptOutcome::Commands { commands, message } => {
                // All edits from one Scheme command batch undo as one unit.
                self.begin_undo_group();
                // Merge runs of adjacent `Insert`s so a script that inserts
                // character-by-character pays one tree-sitter reparse + LSP
                // did_change instead of one per character. Safe only when no
                // `after-change-functions` hook would observe the per-edit
                // granularity; undo is unaffected (the batch is one group).
                let commands = if self.has_active_hook("after-change-functions") {
                    commands
                } else {
                    coalesce_inserts(commands)
                };
                // A failed `GuardBufferUnchanged` in the batch aborts everything
                // after it: the script computed those commands against text the
                // user has since edited, so their byte offsets are stale.
                self.script_batch_stale = false;
                // Repetition 2..N of a counted command: its kills extend the
                // first run's kill-ring entry (see `dispatch_counted`).
                let has_step = commands
                    .iter()
                    .any(|c| matches!(c, EditorCommand::CountRepeatStep));
                self.kill_append =
                    self.count_repeat.as_ref().is_some_and(|r| r.done > 0) && has_step;
                self.with_deferred_mcp_reconcile(cx, |this, cx| {
                    for command in commands {
                        if this.script_batch_stale {
                            break;
                        }
                        this.apply_command(command, cx);
                    }
                });
                self.kill_append = false;
                self.sync_appended_kill(cx);
                self.evil_clamp_cursor();
                self.script_batch_stale = false;
                // `render-buffer` may have redirected icon/overlay writes to a
                // sidebar buffer for this batch; that scope ends here.
                self.render_redirect = None;
                self.end_undo_group();
                // A chained counted run (`3x` on a Scheme command) that errored
                // never reached its `(count-repeat-step)`: end the chain here,
                // squashing the runs that did apply, or `count_repeat` stays set
                // (corrupting later kills) and the undo steps stay split.
                if !has_step
                    && message.as_deref().is_some_and(|m| m.starts_with("error: "))
                    && let Some(r) = self.count_repeat.take()
                {
                    self.squash_undo_since(&r.undo_base);
                }
                if let Some(message) = message {
                    self.echo(message, cx);
                }
            }
            ScriptOutcome::Candidates {
                source,
                query_id,
                candidates,
            } => {
                // `usize::MAX` is the minibuffer's dynamic `completing-read`;
                // real source indices belong to Helm.
                if source == usize::MAX {
                    // The minibuffer has no annotation column — keep just the
                    // candidate text.
                    let names = candidates.into_iter().map(|(c, _)| c).collect();
                    self.mb_set_dynamic_candidates(query_id, names, cx);
                } else if source == usize::MAX - 1 {
                    // Helm preview lines (candidate text only).
                    let lines = candidates.into_iter().map(|(c, _)| c).collect();
                    self.helm_set_preview(query_id, lines, cx);
                } else {
                    self.helm_set_candidates(source, query_id, candidates, cx);
                }
            }
            ScriptOutcome::Capf { start, end, items } => {
                self.apply_capf_result(start, end, items, cx);
            }
        }
    }

    /// Deliver a finished ANVIL REPL evaluation to its Scheme callback. The
    /// result is rendered as a single string (errors keep the `error: …` prefix
    /// the config engine uses), and handed to the named callback in the *main*
    /// engine, whose `(append-to-buffer …)` / `(message …)` then flows back
    /// through the normal outcome drain — exactly like a subprocess callback.
    fn apply_anvil_outcome(&mut self, outcome: AnvilOutcome, cx: &mut Context<Self>) {
        match outcome {
            AnvilOutcome::Result {
                callback,
                result,
                output,
            } => {
                // The REPL transcript renders natively, in place before the
                // input region (see `anvil_repl`).
                if callback == anvil_repl::ANVIL_REPL_CALLBACK {
                    let entry = anvil_repl::format_repl_result(&result, output.as_deref());
                    self.anvil_repl_render(&entry, cx);
                    return;
                }
                self.script
                    .dispatch_action(&callback, Some(&anvil_callback_payload(result, output)));
            }
            // Image-backed completion candidates → the normal completion popup.
            // Empty means no live binding matches; show "No completions" rather
            // than falling through to LSP (the REPL has no language server).
            AnvilOutcome::Completions { start, end, items } => {
                let Some(range) = self.completion_reply_range(start, end) else {
                    return; // the buffer changed under the request
                };
                let items = items
                    .into_iter()
                    .map(|label| CompletionItem {
                        insert_text: label.clone(),
                        label,
                        detail: None,
                        kind: None,
                        documentation: None,
                        additional_edits: Vec::new(),
                        data: serde_json::Value::Null,
                        resolved: true,
                    })
                    .collect();
                self.show_completion(items, range, cx);
            }
        }
    }

    // --- Accessors used by the element ------------------------------------

    pub fn cursor_offset(&self) -> usize {
        if self.active.selection_reversed {
            self.active.selected_range.start
        } else {
            self.active.selected_range.end
        }
    }

    pub fn set_layout(
        &mut self,
        lines: Vec<LineLayout>,
        bounds: Bounds<Pixels>,
        line_height: Pixels,
        char_width: Pixels,
        word_wrap: bool,
    ) {
        self.lines = lines;
        self.last_bounds = Some(bounds);
        self.line_height = line_height;
        self.viewport_height = bounds.size.height;
        self.viewport_width = bounds.size.width;
        self.char_width = char_width;
        self.word_wrap = word_wrap;

        let cw = f32::from(char_width);
        let lh = f32::from(line_height);
        let cols = if cw > 0.0 {
            (f32::from(bounds.size.width) / cw).floor().max(0.0) as usize
        } else {
            0
        };
        let rows = if lh > 0.0 {
            (f32::from(bounds.size.height) / lh).floor().max(0.0) as usize
        } else {
            0
        };
        if cols > 0 && rows > 0 && (cols, rows) != self.last_viewport_cells {
            self.last_viewport_cells = (cols, rows);
            self.run_hook("window-resize-hook");
        }
    }

    /// Record (or clear) the completion popup's painted geometry, so a click can
    /// be hit-tested to a candidate row in `on_mouse_down`.
    pub fn report_completion_popup(&mut self, hit: Option<PopupHit>) {
        self.completion_popup_hit = hit;
    }

    /// Record the fold chevrons' painted regions (selected pane), so a click in
    /// the gutter can be hit-tested to a fold line in `on_mouse_down`.
    pub fn report_fold_hitboxes(&mut self, hits: Vec<FoldHitbox>) {
        self.fold_hitboxes = hits;
    }

    /// Horizontal scroll of the selected pane (0 when word-wrap is on).
    pub fn h_scroll(&self) -> Pixels {
        self.h_scroll_offset
    }

    fn point(&self) -> usize {
        self.cursor_offset()
    }

    fn keyboard_quit(&mut self, cx: &mut Context<Self>) {
        // C-g also abandons a remote-file operation stuck on the network.
        if crate::remote::cancel(self.remote_scope) > 0 {
            self.echo("Quit (cancelled the remote operation)", cx);
        }
        if self.minibuffer.is_some() {
            self.mb_abort(cx);
            return;
        }
        let p = self.point();
        self.collapse_to(p);
        self.pending_keys.clear();
        self.avy_hints.clear(); // cancel any pending avy jump
        self.active.ghost = None; // C-g dismisses an inline suggestion
        if self.has_extra_cursors() {
            self.mc_clear(cx); // C-g collapses back to a single cursor
        }
        // Emacs C-g also quits running Lisp: a runaway `M-:` / C-x C-e loop,
        // or a command stuck in a loop, unwinds instead of wedging scripting.
        if self.script.interrupt_running() {
            self.echo("Quit (interrupted the running evaluation)", cx);
            return;
        }
        self.echo("Quit", cx);
    }

    /// Public entry point for logging a status message to the echo area and the
    /// `*Messages*` buffer. Used by the launch-time auto-update flow, which runs
    /// from the workspace and has no direct access to the private `echo`.
    pub fn message(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.echo(message, cx);
    }

    /// Execute an [`EditorCommand`] triggered from a native OS or in-window menu.
    pub(crate) fn run_menu_command(&mut self, cmd: EditorCommand, cx: &mut Context<Self>) {
        self.apply_command(cmd, cx);
        cx.notify();
    }

    /// Dispatch a named Scheme command triggered from a native OS or in-window menu.
    pub(crate) fn run_scheme_command(&mut self, name: &str, cx: &mut Context<Self>) {
        self.publish_point();
        self.script.dispatch_action(name, None);
        cx.notify();
    }

    /// Create and switch to a fresh empty `[No Name]` buffer in the selected pane.
    pub(crate) fn new_empty_buffer(&mut self, cx: &mut Context<Self>) {
        let mut n = 1;
        let name = loop {
            let candidate = if n == 1 {
                "[No Name]".to_string()
            } else {
                format!("[No Name]<{n}>")
            };
            if !self.has_buffer(&candidate) {
                break candidate;
            }
            n += 1;
        };
        self.switch_to_doc(make_document(name, None, ""));
        self.after_activation(true, cx);
    }

    /// Switch to `*scratch*` in the selected pane (creating it if killed).
    pub(crate) fn open_scratch_buffer(&mut self, cx: &mut Context<Self>) {
        if self.has_buffer("*scratch*") {
            self.switch_to_buffer_in_current_pane("*scratch*", true, cx);
        } else {
            self.switch_to_doc(make_document("*scratch*".into(), None, ""));
            self.after_activation(true, cx);
        }
        cx.notify();
    }

    /// Directory and suggested filename for a native Save As dialog on the
    /// active buffer.
    pub(crate) fn active_directory_and_name(&self) -> (PathBuf, Option<String>) {
        if let Some(path) = self.active.path.as_deref() {
            let dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(&self.process_cwd));
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .or_else(|| Some(self.active.name.clone()));
            (dir, name)
        } else {
            let suggested = (!self.active.name.starts_with('*')
                && !self.active.name.starts_with('['))
            .then(|| self.active.name.clone());
            (PathBuf::from(&self.process_cwd), suggested)
        }
    }

    /// Write the active buffer to `path` (called after the OS Save As dialog
    /// already confirmed overwrite).
    pub(crate) fn write_active_to_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.write_file(&path.to_string_lossy(), true, cx);
    }

    fn echo(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = message.into();
        let line = self.status.to_string();
        self.messages.push(line.clone());
        self.echo_count += 1;
        // Append live to `*Messages*` if it's open (active or any pane/inactive),
        // so the buffer accumulates like Emacs's `*Messages*`.
        self.append_to_log_buffer("*Messages*", &line);
        cx.notify();
    }

    /// Flip a boolean `Settings` option (stored as `"true"`/`"false"`) given its
    /// `current` value, then echo `"<label> enabled/disabled"`. Used by the
    /// `toggle-*` commands so the set-then-report dance lives in one place.
    fn toggle_setting(
        &mut self,
        key: impl Into<String>,
        current: bool,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        let key = key.into();
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.set(key, crate::settings::OptionValue::Bool(!current));
        });
        self.script
            .set_options(cx.global::<crate::settings::Settings>().snapshot());
        self.echo(
            format!("{label} {}", if current { "disabled" } else { "enabled" }),
            cx,
        );
    }

    /// Recompute the active buffer's git-gutter (diff-hl) marks: its working-tree
    /// text (the live rope, so marks track unsaved edits) diffed against HEAD.
    /// Cleared when the gutter is disabled or the buffer isn't visiting a file.
    /// Only repaints when the marks actually changed, so it's cheap to call from
    /// frequent hooks (save / find-file). Driven by `magit-gutter-refresh`.
    fn refresh_git_gutter(&mut self, cx: &mut Context<Self>) {
        let enabled = cx.global::<crate::settings::Settings>().magit_gutter();
        let new_marks: HashMap<usize, DiffMark> = if enabled {
            match self.active.path.clone() {
                // A remote file's repository isn't on this machine.
                Some(path) if !crate::remote::is_remote(&path) => {
                    let text = self.active.buffer.full_text();
                    crate::git::git_diff_marks(&path, &text)
                        .into_iter()
                        .collect()
                }
                _ => HashMap::new(),
            }
        } else {
            HashMap::new()
        };
        if new_marks != self.active.diff_marks {
            self.active.diff_marks = new_marks;
            cx.notify();
        }
    }

    /// Append a line to a log buffer, creating it (as an inactive editable
    /// buffer) the first time so it shows up in the buffer list. Never switches
    /// to it or steals focus.
    fn append_to_log_buffer(&mut self, name: &str, line: &str) {
        let entry = format!("{line}\n");
        let lh = f32::from(self.line_height);
        if self.active.name == name {
            let end = self.active.buffer.len();
            self.active.buffer.replace(end..end, &entry);
            self.lines.clear();
            let id = self.active.id;
            self.multiplexer_host_on_text_edit(id, end, end, "", &entry);
        } else if let Some(doc) = self.inactive_doc_mut(name) {
            let doc_id = doc.id;
            let end = doc.buffer.len();
            doc.buffer.replace(end..end, &entry);
            // Bound growth (only while not being viewed): keep the last N lines.
            let lines = doc.buffer.line_count();
            let mut trimmed = None;
            if lines > LOG_BUFFER_LINES_CAP {
                let dropped = lines - LOG_BUFFER_LINES_CAP;
                let cut = doc.buffer.line_range(dropped).start;
                doc.buffer.replace(0..cut, "");
                doc.reset_undo(); // unrecorded edit: old records are stale
                // Shift point/mark back with the text they sat on (a position
                // inside the dropped head pins to the new start), and the view
                // up by the dropped rows so it keeps showing the same lines.
                let r = doc.selected_range.clone();
                doc.selected_range = doc
                    .buffer
                    .clamp_range(r.start.saturating_sub(cut)..r.end.saturating_sub(cut));
                let scroll = f32::from(doc.scroll_offset) - dropped as f32 * lh;
                doc.scroll_offset = px(scroll.max(0.0));
                trimmed = Some((cut, dropped, doc.buffer.len()));
            }
            if trimmed.is_some() {
                self.multiplexer_host_on_doc_replaced(doc_id);
            } else {
                self.multiplexer_host_on_text_edit(doc_id, end, end, "", &entry);
            }
            // A non-selected window showing the log keeps its own point and
            // scroll: shift those the same way, or its view drifts a line per
            // message (and its point can run past the shortened text).
            if let Some((cut, dropped, len)) = trimmed {
                for pane in self.panes.iter_mut().filter(|p| p.buffer == name) {
                    pane.point = pane.point.saturating_sub(cut).min(len);
                    let scroll = f32::from(pane.scroll) - dropped as f32 * lh;
                    pane.scroll = px(scroll.max(0.0));
                }
            }
        } else {
            self.inactive
                .push(make_log_document(name.to_string(), &entry));
            self.sync_buffers(); // now visible in `(buffer-names)` / helm-buffers
        }
    }

    /// Switch to the editable log buffer `name`, creating it from the
    /// scrollback ring `ring` selects if it doesn't exist yet (`C-h e`:
    /// `*Messages*`; `C-h l`: `*lsp-log*`, the captured server stderr). New
    /// lines append live (see [`Self::append_to_log_buffer`]).
    fn open_log_buffer(
        &mut self,
        name: &str,
        ring: fn(&Self) -> &BoundedRing,
        cx: &mut Context<Self>,
    ) {
        if self.active.name == name {
            return;
        }
        if let Some(index) = self.inactive_index(name) {
            self.activate(index, true, cx);
        } else {
            let ring = ring(self);
            let text = if ring.is_empty() {
                String::new()
            } else {
                format!("{}\n", ring.join("\n"))
            };
            self.switch_to_doc(make_log_document(name.to_string(), &text));
            self.move_to(self.active.buffer.len(), cx);
        }
    }

    /// Pop `*lsp-log*` into a split below the current pane (focus stays on the
    /// file), unless it's already shown. Called when an external server starts.
    fn open_lsp_log_split(&mut self, cx: &mut Context<Self>) {
        if self.panes.iter().any(|p| p.buffer == "*lsp-log*") {
            return;
        }
        // The file keeps this share of the split (on top); the log gets the rest.
        const LSP_LOG_SPLIT_RATIO: f32 = 0.75;
        let origin = self.selected_pane;
        let new_id = self.next_pane_id;
        self.split_window_ratio(SplitAxis::Vertical, LSP_LOG_SPLIT_RATIO, cx);
        self.select_pane(new_id, cx);
        self.open_log_buffer("*lsp-log*", |e| &e.lsp_log, cx); // render into the new (selected) pane
        self.select_pane(origin, cx); // hand focus back to the file
    }

    // --- Minibuffer -------------------------------------------------------

    /// Whether `hook` has at least one Scheme function registered — lets edit
    /// coalescing avoid changing observable behaviour for hooks that watch every
    /// individual change (e.g. `after-change-functions`).
    fn has_active_hook(&self, hook: &str) -> bool {
        self.hooks.get(hook).is_some_and(|fns| !fns.is_empty())
    }

    /// Run every Scheme function registered on `hook` (Emacs lifecycle hooks like
    /// `after-save-hook`, `find-file-hook`, `after-change-functions`). No-op —
    /// and no thread hop — when nothing is registered.
    fn run_hook(&mut self, hook: &str) {
        let Some(functions) = self.hooks.get(hook) else {
            return;
        };
        if functions.is_empty() {
            return;
        }
        let functions = functions.clone();
        self.publish_point();
        for function in functions {
            self.script.dispatch_action(&function, None);
        }
    }

    /// Publish the active buffer name, point line, and directory so
    /// `(buffer-line)` / `(current-buffer)` / `(buffer-directory)` see the buffer
    /// as of command invocation. The directory is the visited file's parent
    /// (Emacs's buffer-local `default-directory`), or the process cwd when the
    /// buffer visits no file — what magit resolves the repo from.
    fn publish_point(&self) {
        let point = self.point();
        let directory = self
            .active
            .path
            .as_deref()
            .and_then(crate::remote::parent_of)
            .map(|d| d.to_string_lossy().into_owned())
            .or_else(|| {
                self.active_terminal_cwd()
                    .map(|d| d.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| self.process_cwd.clone());
        let (tab_group_directory, tab_group_directory_is_terminal) = self
            .active_tab_group_directory_source()
            .map(|(dir, is_term)| (dir.to_string_lossy().into_owned(), is_term))
            .unwrap_or_default();
        let region = self.region().map(|r| (r.start, r.end));
        let selections = self.all_selections();
        let props = self
            .active
            .overlays
            .props
            .iter()
            .map(|(r, k, v)| (r.start, r.end, k.clone(), v.clone()))
            .collect();
        let locals = self
            .active
            .locals
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // Diagnostics as flat records "line\tcol\tseverity\tmessage" (message
        // tabs/newlines flattened so each diagnostic stays one record).
        let diagnostics = self
            .active_diagnostics()
            .into_iter()
            .map(|d| {
                let (line, col) = self.active.buffer.byte_to_position(d.range.start);
                let sev = d.severity.as_str();
                let msg = d.message.replace(['\t', '\n'], " ");
                format!("{line}\t{col}\t{sev}\t{msg}")
            })
            .collect();
        let windows = self.layout.leaves();
        self.script.set_snapshot(crate::script::EditorSnapshot {
            name: self.active.name.clone(),
            line: self.active.buffer.line_index_at_byte(point),
            directory,
            tab_group_directory,
            tab_group_directory_is_terminal,
            path: self
                .active
                .path
                .as_deref()
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
            point,
            // O(1) copy-on-write clone of the rope; read bridges materialize
            // only the slice they need, off the UI thread.
            text: self.active.buffer.rope().clone(),
            tick: self.active.buffer.tick(),
            narrow: self.active.narrow.as_ref().map(|r| (r.start, r.end)),
            read_only: self.active.read_only,
            region,
            selections,
            props,
            locals,
            // Registered hooks (registration order per hook): describe-variable
            // renders a hook's live registrations instead of a decoy value.
            // Keys with NO registered functions are dropped: remove-hook
            // retains an empty key, and an empty entry would be offered by
            // C-h v only to fall through to "No variable named …".
            // Cost note: this clone rides the same full-snapshot rebuild as
            // props/locals/diagnostics (the ArcSwap gets a fresh
            // EditorSnapshot per publish), so it adds nothing asymptotic at
            // hook-table sizes (tens of entries). If hooks ever grow, the
            // fix is Arc<Vec<(String, Vec<String>)>> in the snapshot, not a
            // per-publish filter.
            hooks: self
                .hooks
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            diagnostics,
            window_buffers: windows
                .iter()
                .map(|&id| {
                    // The selected pane shows the live active buffer; others
                    // show whatever their `pane.buffer` records.
                    let name = if id == self.selected_pane {
                        self.active.name.clone()
                    } else {
                        self.panes
                            .iter()
                            .find(|p| p.id == id)
                            .map_or_else(|| self.active.name.clone(), |p| p.buffer.clone())
                    };
                    (id, name)
                })
                .collect(),
            windows,
            selected_window: self.selected_pane,
            zoomed_window: self.zoomed_pane(),
            lsp_ready: self.active_lsp_ready(),
            visible_lines: self.visible_line_range(),
            viewport_cols: self.last_viewport_cells.0,
            viewport_rows: self.last_viewport_cells.1,
            cursor_screen_row: self.cursor_screen_row(),
            evil_enabled: self.evil != EvilState::Disabled,
            helix_enabled: self.modal_helix,
            kbd_macro_recording: self.macro_recording.is_some(),
            prefix_count: self.prefix_count,
            prefix_arg: self.uarg.pending,
            rect_mark: self.rect_mark_active(),
            evil_state: self.evil.as_str().to_string(),
            search_query: self.search_query.clone().unwrap_or_default(),
            search_forward: self.evil_search_forward,
            marks: self.active_marks(),
            language: self
                .active
                .modes
                .active_language()
                .unwrap_or("")
                .to_string(),
            tree: self
                .active
                .highlighter
                .as_ref()
                .and_then(|h| h.tree().cloned()),
            major_mode: self.active.modes.major().to_string(),
            minor_modes: self.active_minor_names().join(" "),
            mode_stack: self.active.modes.names().join(" "),
            grid: self.active.grid.as_deref().map(|g| g.snapshot()),
            hex: self.active.hex.as_deref().map(|h| h.snapshot()),
            prose: self.active.prose.as_deref().map(|p| {
                let text = self.active.buffer.full_text();
                let eff_font = p.effective_font_size(self.text_scale_steps(&self.active.name));
                let mut tmp = p.snapshot(eff_font);
                if !p.is_fresh(&text) {
                    let parsed = crate::prose::parse::parse_markdown(&text);
                    let stats = crate::prose::stats::compute_stats(&text, &parsed);
                    tmp.words = stats.words;
                    tmp.chars = stats.chars;
                    tmp.sentences = stats.sentences;
                    tmp.paragraphs = stats.paragraphs;
                    tmp.reading_minutes = stats.reading_minutes;
                    tmp.headings = parsed
                        .headings
                        .iter()
                        .map(|h| (h.level, h.title.clone(), h.start, h.section_words))
                        .collect();
                }
                tmp
            }),
            terminal_shell_env: self
                .active_terminal_id()
                .and_then(|tid| self.terminals.get(&tid))
                .and_then(|t| t.shell_env.label.clone())
                .unwrap_or_default(),
            terminal_env_vars: self
                .active_terminal_id()
                .and_then(|tid| self.terminals.get(&tid))
                .map(|t| {
                    t.shell_env
                        .vars
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }

    /// Publish a snapshot built from the inactive buffer at `idx` (its text, name,
    /// path, and buffer-locals) so a `call_action` run sees that buffer rather than
    /// the active one. Only the fields the Org fontifier reads are filled — point,
    /// region, windows, and the rest stay at their defaults, since `org--fontify`
    /// never reads them. Restore with [`publish_point`](Self::publish_point).
    fn publish_inactive_snapshot(&self, idx: usize) {
        let doc = &self.inactive[idx];
        self.script.set_snapshot(crate::script::EditorSnapshot {
            name: doc.name.clone(),
            path: doc
                .path
                .as_deref()
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
            // O(1) copy-on-write clone of the rope, as in `publish_point`.
            text: doc.buffer.rope().clone(),
            tick: doc.buffer.tick(),
            read_only: doc.read_only,
            locals: doc
                .locals
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            ..Default::default()
        });
    }

    /// The cursor's row within the viewport, in display rows (folds collapsed) —
    /// the distance from the first visible row to the cursor's row. Paired with
    /// [`scroll_cursor_to_row`](Self::scroll_cursor_to_row) to keep a buffer
    /// visually stable across an in-place re-render.
    fn cursor_screen_row(&self) -> usize {
        let lh = f32::from(self.line_height).max(1.0);
        let first = (f32::from(self.active.scroll_offset) / lh).floor().max(0.0) as usize;
        let cursor = self.display_row_of_line(self.active.buffer.line_index_at_byte(self.point()));
        cursor.saturating_sub(first)
    }

    /// Scroll so the cursor's row sits `row` rows below the top of the viewport
    /// (clamped to the scrollable range), undoing the jump a re-render + cursor
    /// move would otherwise cause.
    fn scroll_cursor_to_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let lh = f32::from(self.line_height);
        let vh = f32::from(self.viewport_height);
        if lh <= 0.0 {
            return;
        }
        let cursor = self.display_row_of_line(self.active.buffer.line_index_at_byte(self.point()));
        let first = cursor.saturating_sub(row);
        let max = self.max_scroll_offset(vh);
        self.active.scroll_offset = px((first as f32 * lh).clamp(0.0, max));
        self.multiplexer_client_sync_active_scroll();
        cx.notify();
    }

    /// First/last buffer line currently on screen (exclusive end), for scoping
    /// avy's jump hints to the visible region. Uses the painted layout when
    /// available so wrapped/folded buffers resolve to the exact visible lines.
    fn visible_line_range(&self) -> (usize, usize) {
        if self.active.prose.is_some() {
            if let Some(geom) = self.prose_geom.get(&self.selected_pane) {
                let top = geom.y_top - 40.0;
                let bot = geom.y_bot + 40.0;
                let mut first = None;
                let mut last = 0usize;
                for line in &geom.lines {
                    let ly = f32::from(line.origin.y);
                    let lh = f32::from(line.total_height);
                    if ly + lh < top || ly > bot {
                        continue;
                    }
                    let idx = self.active.buffer.line_index_at_byte(line.range.start);
                    if first.is_none() {
                        first = Some(idx);
                    }
                    last = idx + 1;
                }
                if let Some(f) = first {
                    return (f, last.min(self.active.buffer.line_count()));
                }
            }
            return (0, self.active.buffer.line_count());
        }
        if let (Some(first), Some(last)) = (self.lines.first(), self.lines.last()) {
            let f = self.active.buffer.line_index_at_byte(first.range.start);
            let l = self.active.buffer.line_index_at_byte(last.range.start) + 1;
            return (f, l.min(self.active.buffer.line_count()));
        }
        let lh = f32::from(self.line_height).max(1.0);
        let first_row = (f32::from(self.active.scroll_offset) / lh).floor().max(0.0) as usize;
        let rows = (f32::from(self.viewport_height) / lh).ceil() as usize + 1;
        let first = self.buffer_line_at_visual_row(first_row);
        let last = (self.buffer_line_at_visual_row(first_row + rows) + 1)
            .min(self.active.buffer.line_count());
        (first, last)
    }

    /// Whether the active buffer has a ready, opened LSP server (for the Scheme
    /// The ready language server currently tracking the active buffer, if any.
    fn active_lsp_server(&self) -> Option<&LspServer> {
        let language = self.active_language()?;
        let uri = self.active_uri();
        self.servers
            .get(&language)
            .filter(|s| s.ready && s.open.contains(&uri))
    }

    /// `(lsp-server-ready?)` guard).
    pub(super) fn active_lsp_ready(&self) -> bool {
        self.active_lsp_server().is_some()
    }

    /// Names of the LSP servers that are running and ready, for the mode-line
    /// `lsp …` indicator. Keyed by language id; sorted for a stable order since
    /// `servers` is a `HashMap`.
    pub fn active_lsp_servers(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .servers
            .iter()
            .filter(|(_, server)| server.ready)
            .map(|(key, _)| key.clone())
            .collect();
        names.sort();
        names
    }
}

fn prev_grapheme(s: &str, cursor: usize) -> usize {
    s[..cursor]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(i, _)| i)
}

/// The grapheme boundary immediately after `cursor` in `s`.
fn next_grapheme(s: &str, cursor: usize) -> usize {
    s[cursor..]
        .graphemes(true)
        .next()
        .map_or(cursor, |g| cursor + g.len())
}

/// Compose the trailing-token indent rules with the structural result. A line
/// ending in an `indent-after` token opens the next line at least one `step` past
/// the current line (`max`, so it never *reduces* a deeper structural indent). A
/// line ending in an `align-after` token pins the next line to the current line's
/// column. Neither list matching leaves the structural result untouched.
fn apply_trailing_rule(
    structural: usize,
    cur: usize,
    step: usize,
    tok: &str,
    indent_after: &str,
    align_after: &str,
) -> usize {
    // A word rule must be the whole token (`main` is not `in`); a punctuation
    // rule also matches glued to the end of one (YAML's `key:`, `x->`).
    let hit = |rule: &str| {
        rule == tok || (tok.ends_with(rule) && !rule.chars().any(char::is_alphanumeric))
    };
    if indent_after.split_whitespace().any(hit) {
        structural.max(cur + step)
    } else if align_after.split_whitespace().any(hit) {
        cur
    } else {
        structural
    }
}

/// Expand a leading `~/` to the home directory.
fn expand_path(input: &str) -> String {
    crate::util::expand_tilde(input)
}

/// Decode an image file into a GPUI [`RenderImage`] (RGBA → BGRA, the byte order
/// the renderer's atlas expects). Returns `None` if the file is missing or not a
/// decodable image. Runs on a background thread (it can be slow for big files).
fn load_inline_image(path: &Path) -> Option<CachedImage> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?;
    let mut rgba = decoded.into_rgba8();
    let (width, height) = rgba.dimensions();
    // GPUI's sprite atlas samples BGRA; swap the red/blue channels in place.
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let frame = image::Frame::new(rgba);
    let data = Arc::new(RenderImage::new(vec![frame]));
    Some(CachedImage {
        data,
        width,
        height,
    })
}

/// The highlighting language for a file, by exact basename then extension.
/// The basename check (the filenames column of `highlight::LANGUAGES`) is how
/// extensionless config files like Dune's `dune-project` match. On the
/// extension side, bundled grammars win; otherwise a grammar a user installed
/// at runtime (M-x install-language) may claim the extension — checked so
/// opening the file highlights without a restart.
fn language_for_path(path: &Path) -> Option<&'static str> {
    if let Some(lang) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(highlights::highlight::language_for_filename)
    {
        return Some(lang);
    }
    let ext = path.extension().and_then(|e| e.to_str())?;
    highlights::highlight::language_for_extension(ext)
        .or_else(|| highlights::grammar::language_for_extension(ext))
}

/// A blank document with the shared default editing state (empty selection, a
/// fresh undo tree, no overlays/locals/faces). The `make_*` constructors layer
/// the buffer contents, mode stack, and any special/hooks flags on top via
/// struct-update syntax, so the ~15 invariant fields live in one place.
fn blank_document(
    name: String,
    path: Option<PathBuf>,
    contents: &str,
    modes: ModeStack,
) -> Document {
    Document {
        id: next_doc_id(),
        name,
        path,
        buffer: Buffer::new(contents),
        selected_range: 0..0,
        selection_reversed: false,
        marked_range: None,
        mark_active: false,
        undo: UndoTree::default(),
        scroll_offset: px(0.),
        modes,
        highlighter: None,
        modified: false,
        has_unread_completion: false,
        banner_sent_since_focus: false,
        read_only: false,
        hooks_ran: false,
        init_minors_done: std::collections::HashSet::new(),
        globalized_ran: Vec::new(),
        special: None,
        line_faces: HashMap::new(),
        line_icons: HashMap::new(),
        gutter_dots: HashMap::new(),
        line_images: HashMap::new(),
        prose_remote_blobs: HashMap::new(),
        overlays: Overlays::default(),
        locals: HashMap::new(),
        diff_marks: HashMap::new(),
        ghost: None,
        grid: None,
        grid_stash: None,
        hex: None,
        prose: None,
        prose_stash: None,
        repl_input: None,
        narrow: None,
        remote: None,
        tab_icon: None,
        tab_tier: None,
    }
}

/// The mode stack of a Scheme buffer. Scheme keeps the `steel` major mode
/// (keymaps, hooks, built-in LSP); config / extension Scheme (`macros`: under
/// the config dir, or `*.macros.scm`) instead gets the editor-aware
/// `macros-steel` mode and `macros-scheme` server — completion/hover/
/// diagnostics over the editor API. Both highlight with Scheme's grammar.
fn scheme_mode_stack(macros: bool) -> ModeStack {
    ModeStack::with_major(if macros {
        Mode::new("macros-steel").with_language("macros-scheme")
    } else {
        Mode::new("steel").with_language("scheme")
    })
}

/// Create the filesystem watcher, or `None` if it can't start (auto-revert /
/// live-refresh then no-op). In test builds the watcher is off BY DEFAULT —
/// its thread fires real (nondeterministic) events and dropping/sending from
/// that thread would wake the drain task on a foreign thread — but the real
/// `new_debouncer` path is still compiled in and reachable: a test that wants
/// to exercise watcher setup / `reconcile_watches` / the debouncer callback
/// clears the suppression with [`set_fs_watcher_suppressed`] (gpui-ce's
/// foreign-thread assert is already disabled by `test_context`'s
/// `allow_parking`). Previously the whole thing was `#[cfg(test)]`'d out,
/// which made those paths untestable.
fn new_fs_debouncer(
    fs_tx: futures::channel::mpsc::UnboundedSender<Vec<PathBuf>>,
) -> Option<Debouncer<RecommendedWatcher>> {
    #[cfg(test)]
    if FS_WATCHER_SUPPRESSED.load(std::sync::atomic::Ordering::SeqCst) {
        drop(fs_tx); // closes the channel; the drain task just ends
        return None;
    }
    new_debouncer(
        Duration::from_millis(400),
        move |res: DebounceEventResult| {
            match res {
                Ok(DebouncedEventBatch::Events(events)) => {
                    let paths: Vec<PathBuf> = events.into_iter().map(|e| e.path).collect();
                    if !paths.is_empty() {
                        let _ = fs_tx.unbounded_send(paths);
                    }
                }
                // The backend dropped events: an empty batch asks
                // `on_fs_events` to treat every watched path as changed.
                Ok(DebouncedEventBatch::Rescan) => {
                    let _ = fs_tx.unbounded_send(Vec::new());
                }
                Ok(_) | Err(_) => {}
            }
        },
    )
    .ok()
}

#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
static FS_WATCHER_SUPPRESSED: AtomicBool = AtomicBool::new(false);

/// Opt tests into (or out of) the real filesystem watcher: `Editor::new` calls
/// [`new_fs_debouncer`], which consults this flag. `test_context` suppresses
/// it; a watcher test clears the flag before creating its editor and can
/// restore it afterwards. NOTE: process-global — while the flag is cleared,
/// every editor created by concurrently running tests gets a live watcher.
#[cfg(test)]
pub(crate) fn set_fs_watcher_suppressed(suppressed: bool) {
    FS_WATCHER_SUPPRESSED.store(suppressed, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn fs_watcher_suppressed() -> bool {
    FS_WATCHER_SUPPRESSED.load(Ordering::SeqCst)
}

/// Shared test-context bootstrap for every `#[gpui::test]` setup helper:
/// allows foreign-thread wakes (the Scheme engine thread sends outcomes from
/// its own thread; gpui-ce's test scheduler asserts on that unless parking is
/// allowed) and installs default globals. Also suppresses the real filesystem
/// watcher — real events are nondeterministic, and tests that want them opt
/// back in via `set_fs_watcher_suppressed(false)`. Call this before creating
/// the test editor.
#[cfg(test)]
pub(crate) fn test_context(cx: &mut gpui::TestAppContext) {
    cx.background_executor.allow_parking();
    set_fs_watcher_suppressed(true);
    cx.update(|cx| {
        cx.set_app_identity(crate::notify::APP_IDENTIFIER, crate::notify::APP_NAME);
        cx.set_global(crate::theme::Theme::default());
        cx.set_global(crate::settings::Settings::default());
    });
}

/// Build a fresh document for `contents`, choosing modes/highlighter by file type.
fn make_document(name: String, path: Option<PathBuf>, contents: &str) -> Document {
    let language = path.as_deref().and_then(language_for_path);
    let (modes, highlighter) = match language {
        Some("scheme") => {
            let macros = path
                .as_deref()
                .is_some_and(crate::runtime::is_macros_scheme_path);
            (scheme_mode_stack(macros), Highlighter::scheme())
        }
        // Other languages: a major mode named after the language, with its
        // bundled tree-sitter grammar (if any) for highlighting.
        Some(lang) => (
            ModeStack::with_major(Mode::new(lang).with_language(lang)),
            Highlighter::for_language(lang),
        ),
        None => (ModeStack::fundamental(), None),
    };
    Document {
        highlighter,
        ..blank_document(name, path, contents, modes)
    }
}

/// A normal (editable) buffer for logs like `*Messages*` — `special: None` so
/// it can be edited/copied, `messages-mode` (no language) so no LSP/highlighter
/// runs on it, `hooks_ran` so it never tries to start a server.
fn make_log_document(name: String, contents: &str) -> Document {
    let modes = ModeStack::with_major(Mode::new("messages-mode"));
    Document {
        hooks_ran: true,
        ..blank_document(name, None, contents, modes)
    }
}

/// A read-only program-generated buffer (the magit pattern): no file, no
/// highlighter, major mode `mode` stacked on `fundamental` so its keymap
/// resolves. Hooks are marked run (these buffers don't take mode hooks).
fn make_special_document(name: String, mode: &str, contents: &str) -> Document {
    let modes = ModeStack::with_major(Mode::new(mode));
    Document {
        hooks_ran: true,
        special: Some(mode.to_string()),
        ..blank_document(name, None, contents, modes)
    }
}

/// Filesystem completions for a (possibly partial) path: entries in the
/// directory part whose names start with the filename part, as full paths.
fn file_completions(input: &str) -> Vec<String> {
    let expanded = expand_path(input);
    let (dir, prefix) = if expanded.ends_with('/') {
        (PathBuf::from(&expanded), String::new())
    } else {
        let path = Path::new(&expanded);
        let dir = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let prefix = path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        (dir, prefix)
    };
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                let mut full = dir.join(&name).to_string_lossy().into_owned();
                if entry.path().is_dir() {
                    full.push('/');
                }
                out.push(full);
            }
        }
    }
    out.sort();
    out
}

/// Render completion candidates for the echo area, capped so a long list
/// doesn't overflow the line.
fn format_candidates(candidates: &[String]) -> String {
    const MAX_SHOWN: usize = 12;
    let shown = candidates.len().min(MAX_SHOWN);
    let mut out = format!(
        "{} matches: {}",
        candidates.len(),
        candidates[..shown].join("  ")
    );
    if candidates.len() > shown {
        out.push_str("  …");
    }
    out
}

/// The trailing Scheme symbol token of `s`, as a `(start, token)` pair where
/// `token == &s[start..]`. The token runs back to the previous delimiter —
/// whitespace or one of `()[]{}'`\``,";` — so completing it leaves the rest of
/// the expression (open parens, earlier args) untouched.
fn scheme_symbol_token(s: &str) -> (usize, &str) {
    let is_delim = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '\'' | '`' | ',' | '"' | ';'
            )
    };
    let start = s
        .char_indices()
        .rev()
        .find(|(_, c)| is_delim(*c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    (start, &s[start..])
}

/// Longest common byte prefix of `items`, trimmed to a char boundary.
fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut end = first.len();
    for item in &items[1..] {
        let common = first
            .bytes()
            .zip(item.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        end = end.min(common);
    }
    first[..first.floor_char_boundary(end)].to_string()
}

/// The startup `default-directory` for fileless buffers: the process cwd, except
/// that a cwd of `/` (what macOS gives apps launched from the Dock or Finder) or
/// an unreadable one falls back to the home directory — as Emacs.app does.
fn startup_directory(cwd: Option<PathBuf>, home: Option<PathBuf>) -> String {
    let dir = match cwd {
        Some(d) if d.parent().is_some() => Some(d),
        cwd => home.or(cwd),
    };
    dir.map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The symbol (identifier) under `point`, for `anvil-doc`. A run of non-delimiter
/// characters around point; `None` if point sits on whitespace or a delimiter.
fn symbol_at(text: &str, point: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let is_sym = |c: u8| {
        !c.is_ascii_whitespace()
            && !matches!(
                c,
                b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b';' | b'\'' | b'`' | b','
            )
    };
    let p = point.min(text.len());
    let mut start = p;
    while start > 0 && is_sym(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = p;
    while end < bytes.len() && is_sym(bytes[end]) {
        end += 1;
    }
    (start < end).then(|| text[start..end].to_string())
}

/// Prettify a chord for display in a transient menu, Emacs-style: `shift-p` →
/// `P`, `ctrl-x` → `C-x`, `alt-a` → `M-a`. Matching still uses the raw chord.
fn pretty_key(key: &str) -> String {
    if let Some(rest) = key.strip_prefix("shift-")
        && rest.chars().count() == 1
    {
        return rest.to_uppercase();
    }
    key.replace("ctrl-", "C-")
        .replace("alt-", "M-")
        .replace("shift-", "S-")
}

/// Prettify a whole space-separated chord sequence (e.g. `"ctrl-x ctrl-t"` →
/// `"C-x C-t"`) for the pending-chord echo. Each chord is run through
/// [`pretty_key`] so the per-chord shift→uppercase rule still applies.
fn pretty_sequence(seq: &str) -> String {
    seq.split(' ').map(pretty_key).collect::<Vec<_>>().join(" ")
}

/// A shifted letter as the literal character it types (shift+f → `"F"`), so a
/// transient row can be declared with the glyph users see (`"F"`, `"G"`).
/// Only bare shift qualifies — ctrl/alt/cmd chords keep their prefixed form.
fn shifted_letter(ks: &Keystroke) -> Option<String> {
    if ks.modifiers.shift
        && !ks.modifiers.control
        && !ks.modifiers.alt
        && !ks.modifiers.platform
        && ks.key.len() == 1
        && ks
            .key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase())
    {
        Some(ks.key.to_ascii_uppercase())
    } else {
        None
    }
}

/// Render a [`Keystroke`] as a chord string like `"ctrl-g"` or `"alt-shift-,"`.
/// Order is fixed (control, alt, shift, platform) so keymap entries can match.
fn chord_string(ks: &Keystroke) -> String {
    let mut s = String::new();
    if ks.modifiers.control {
        s.push_str("ctrl-");
    }
    if ks.modifiers.alt {
        s.push_str("alt-");
    }
    if ks.modifiers.shift {
        s.push_str("shift-");
    }
    if ks.modifiers.platform {
        s.push_str("cmd-");
    }
    s.push_str(&ks.key);
    s
}

/// Ceiling on how many times a universal-argument repeats a command. A repeat
/// is a foreground loop (each iteration reparses, re-lays-out, and re-reveals
/// the cursor), so an unbounded count is a hung window, not a slow command —
/// and the counts that get that large are never typed on purpose. `C-u` held
/// down on key-repeat stacks the ×4 default into the billions within a second;
/// this is the valve that keeps that recoverable.
const MAX_PREFIX_REPEAT: i64 = 100_000;

/// The numeric value of a universal-argument from its parts: an explicit typed
/// number wins; otherwise each `C-u` multiplies the default by 4 (`C-u` = 4,
/// `C-u C-u` = 16, …); with neither, the count is 1. Clamped to
/// [`MAX_PREFIX_REPEAT`] — without it a long `C-u` chain saturates to
/// `i64::MAX` and the repeat loop never returns.
fn prefix_arg_value(digits: Option<i64>, cu: u32) -> i64 {
    let n = match digits {
        Some(n) => n,
        None if cu > 0 => 4i64.saturating_pow(cu.min(31)),
        None => 1,
    };
    n.min(MAX_PREFIX_REPEAT)
}

#[cfg(test)]
mod tests {
    use super::{
        Buffer, EditorCommand, MAX_PREFIX_REPEAT, apply_trailing_rule, file_completions,
        language_for_path, line_span, prefix_arg_value, scheme_symbol_token, symbol_at,
    };

    #[test]
    fn trailing_token_rule_composes_with_structural() {
        // Exercise the composition with sample token lists (both branches),
        // independent of any language's actual config; step 2.
        let (ia, aa, step) = ("->", "in with", 2);
        // A dangling `->` opens the body one step past the current line (col 2),
        // even though the tree only placed us at the match column (col 2 → still 2).
        assert_eq!(apply_trailing_rule(2, 2, step, "->", ia, aa), 4);
        // …but it never *reduces* a deeper structural indent.
        assert_eq!(apply_trailing_rule(6, 2, step, "->", ia, aa), 6);
        // `in` / `with` pin the next line to the current column, ignoring a
        // spurious structural over-indent.
        assert_eq!(apply_trailing_rule(4, 2, step, "in", ia, aa), 2);
        assert_eq!(apply_trailing_rule(0, 2, step, "with", ia, aa), 2);
        // A token in neither list leaves the structural result untouched, and a
        // near-miss (`main` ends in "in") must not match `in`.
        assert_eq!(apply_trailing_rule(4, 2, step, "=", ia, aa), 4);
        assert_eq!(apply_trailing_rule(4, 2, step, "main", ia, aa), 4);
        // No rules configured (another language): structural is returned as-is.
        assert_eq!(apply_trailing_rule(4, 2, step, "->", "", ""), 4);
        // A punctuation rule also matches at the end of a token (YAML `key:`).
        assert_eq!(apply_trailing_rule(0, 2, step, "key:", ":", ""), 4);
        assert_eq!(apply_trailing_rule(2, 2, step, "x->", ia, aa), 4);
    }

    #[test]
    fn universal_argument_value() {
        // C-u alone defaults to 4; stacking C-u multiplies by 4 each time.
        assert_eq!(prefix_arg_value(None, 0), 1); // no argument
        assert_eq!(prefix_arg_value(None, 1), 4); // C-u
        assert_eq!(prefix_arg_value(None, 2), 16); // C-u C-u
        assert_eq!(prefix_arg_value(None, 3), 64); // C-u C-u C-u
        // An explicit typed number wins over the C-u default (C-u 10 == 10).
        assert_eq!(prefix_arg_value(Some(10), 1), 10);
        assert_eq!(prefix_arg_value(Some(0), 0), 0);
        // A long C-u chain (key repeat) must not saturate into an unbounded
        // repeat loop — 4^32 overflows i64, and i64::MAX iterations is a hang.
        assert_eq!(prefix_arg_value(None, 40), MAX_PREFIX_REPEAT);
        assert_eq!(prefix_arg_value(None, 8), 4i64.pow(8)); // still exact below the cap
        // A typed number is clamped the same way.
        assert_eq!(prefix_arg_value(Some(i64::MAX), 0), MAX_PREFIX_REPEAT);
    }

    #[test]
    fn prefix_arg_repeats_motions_and_edits_not_meta() {
        use EditorCommand::*;
        assert!(NextLine.is_repeatable());
        assert!(ForwardChar.is_repeatable());
        assert!(KillLine.is_repeatable());
        assert!(Yank.is_repeatable());
        // Meta/modal commands must run once regardless of the argument.
        assert!(!ExecuteExtendedCommand.is_repeatable());
        assert!(!Quit.is_repeatable());
        assert!(!SaveBuffer.is_repeatable());
    }

    #[test]
    fn scheme_symbol_token_extracts_trailing_symbol() {
        // Bare symbol: whole string is the token.
        assert_eq!(scheme_symbol_token("set-o"), (0, "set-o"));
        // After an open paren: the paren is the delimiter, token starts after it.
        assert_eq!(scheme_symbol_token("(set-o"), (1, "set-o"));
        // Nested call with earlier args: only the trailing token completes.
        assert_eq!(scheme_symbol_token("(foo (bar ba"), (10, "ba"));
        // Just after a delimiter (paren or space) → empty token, nothing to complete.
        assert_eq!(scheme_symbol_token("(foo "), (5, ""));
        assert_eq!(scheme_symbol_token("("), (1, ""));
        // A string literal opens a fresh delimiter boundary.
        assert_eq!(scheme_symbol_token("(load-theme \"mac"), (13, "mac"));
    }

    #[test]
    fn parse_snippet_extracts_fields_in_tab_order() {
        use super::parse_snippet;
        let (text, fields) = parse_snippet("fn ${1:name}($2) {\n    $0\n}");
        assert_eq!(text, "fn name() {\n    \n}");
        // $1 at "name" offset (len 4), $2 right after "(", $0 last.
        assert_eq!(fields, vec![(1, 3, 4), (2, 8, 0), (0, 16, 0)]);
        // A bare "$" with no field is literal.
        let (t2, f2) = parse_snippet("cost is $5 today");
        // "$5" parses as field 5 (no text), leaving the rest literal.
        assert_eq!(t2, "cost is  today");
        assert_eq!(f2, vec![(5, 8, 0)]);
    }

    #[test]
    fn line_span_maps_line_ranges_to_bytes() {
        // "a\nbb\nccc\n" -> lines: "a"(0..1) "bb"(2..4) "ccc"(5..8) ""(9)
        let buf = Buffer::new("a\nbb\nccc\n");
        assert_eq!(line_span(&buf, 0, 1), (0, 2)); // line 0 incl. its '\n'
        assert_eq!(line_span(&buf, 1, 2), (2, 5)); // line 1 incl. its '\n'
        assert_eq!(line_span(&buf, 0, 3), (0, 9)); // lines 0..3 = up to last '\n'
        assert_eq!(line_span(&buf, 1, 1), (2, 2)); // empty range (insert point)
        // End past the last line clamps to end-of-buffer.
        assert_eq!(line_span(&buf, 2, 99), (5, 9));
    }

    use std::path::Path;

    #[test]
    fn transient_keys_prettified() {
        use super::pretty_key;
        assert_eq!(pretty_key("shift-p"), "P");
        assert_eq!(pretty_key("shift-x"), "X");
        assert_eq!(pretty_key("ctrl-x"), "C-x");
        assert_eq!(pretty_key("alt-a"), "M-a");
        assert_eq!(pretty_key("c"), "c");
        assert_eq!(pretty_key("tab"), "tab");
    }

    #[test]
    fn pretty_sequence_prettifies_each_chord() {
        use super::pretty_sequence;
        assert_eq!(pretty_sequence("ctrl-x ctrl-t"), "C-x C-t");
        assert_eq!(pretty_sequence("alt-g n"), "M-g n");
        assert_eq!(pretty_sequence("ctrl-c shift-p"), "C-c P");
        assert_eq!(pretty_sequence("ctrl-x"), "C-x");
    }

    #[test]
    fn language_by_extension() {
        assert_eq!(language_for_path(Path::new("main.scm")), Some("scheme"));
        assert_eq!(language_for_path(Path::new("a.rkt")), Some("racket"));
        assert_eq!(language_for_path(Path::new("paper.tex")), Some("latex"));
        assert_eq!(language_for_path(Path::new("doc.typ")), Some("typst"));
        assert_eq!(language_for_path(Path::new("flow.mmd")), Some("mermaid"));
        assert_eq!(language_for_path(Path::new("query.sql")), Some("sql"));
        assert_eq!(language_for_path(Path::new("app.ex")), Some("elixir"));
        assert_eq!(language_for_path(Path::new("mix.exs")), Some("elixir"));
        assert_eq!(
            language_for_path(Path::new("build.ps1")),
            Some("powershell")
        );
        assert_eq!(language_for_path(Path::new("App.swift")), Some("swift"));
        assert_eq!(language_for_path(Path::new("Program.cs")), Some("csharp"));
        assert_eq!(language_for_path(Path::new("Main.kt")), Some("kotlin"));
        assert_eq!(language_for_path(Path::new("index.php")), Some("php"));
        assert_eq!(language_for_path(Path::new("flake.nix")), Some("nix"));
        assert_eq!(
            language_for_path(Path::new("Dockerfile")),
            Some("dockerfile")
        );
        assert_eq!(language_for_path(Path::new("Makefile")), Some("makefile"));
        assert_eq!(language_for_path(Path::new("config.xml")), Some("xml"));
        assert_eq!(
            language_for_path(Path::new("service.proto")),
            Some("protobuf")
        );
        assert_eq!(language_for_path(Path::new("main.tf")), Some("hcl"));
        assert_eq!(language_for_path(Path::new("config.fish")), Some("fish"));
        assert_eq!(language_for_path(Path::new("notes.txt")), None);
        assert_eq!(language_for_path(Path::new("README")), None);
    }

    #[test]
    fn file_completions_list_directory_entries() {
        // Run from the crate root; complete the bundled font directory.
        let matches = file_completions("assets/fonts/Lilex");
        assert!(
            matches.iter().any(|m| m.ends_with("Lilex-Regular.ttf")),
            "expected Lilex-Regular.ttf in {matches:?}"
        );
        // Every candidate extends the typed prefix.
        assert!(matches.iter().all(|m| m.starts_with("assets/fonts/Lilex")));
    }

    #[test]
    fn startup_directory_falls_back_to_home_for_root_cwd() {
        use super::startup_directory;
        use std::path::PathBuf;
        let home = || Some(PathBuf::from("/Users/me"));
        // Dock / Finder launch: cwd is `/`.
        assert_eq!(startup_directory(Some("/".into()), home()), "/Users/me");
        // Unreadable cwd.
        assert_eq!(startup_directory(None, home()), "/Users/me");
        // Terminal launch keeps the shell's cwd.
        assert_eq!(
            startup_directory(Some("/Users/me/proj".into()), home()),
            "/Users/me/proj"
        );
        // No home either: keep `/` rather than nothing.
        assert_eq!(startup_directory(Some("/".into()), None), "/");
    }

    #[test]
    fn symbol_at_reads_identifier_under_point() {
        let src = "(foo-bar! baz)";
        assert_eq!(symbol_at(src, 3).as_deref(), Some("foo-bar!")); // inside foo-bar!
        assert_eq!(symbol_at(src, 11).as_deref(), Some("baz"));
        assert_eq!(symbol_at(src, 0), None); // on '('
        // Point right after a symbol still picks it up (point at end of word).
        assert_eq!(symbol_at("(a b)", 2).as_deref(), Some("a"));
        // A space flanked by non-symbol chars yields nothing.
        assert_eq!(symbol_at("a  b", 2), None);
    }
}
