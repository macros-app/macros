//! High-level terminal events and RAII observer subscription tokens.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::grid::PromptMark;
use crate::notification::DesktopNotification;

/// Terminal progress indicator state reported via `OSC 9;4;<state>[;<progress>]`
/// (ConEmu / Windows Terminal / Ghostty / iTerm2 / Kitty protocol).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressState {
    /// `OSC 9;4;0` — clear / hide progress indicator.
    #[default]
    Hidden,
    /// `OSC 9;4;1;<pct>` — normal determinate progress (`0..=100`).
    Normal(u8),
    /// `OSC 9;4;2[;<pct>]` — error state.
    Error(Option<u8>),
    /// `OSC 9;4;3` — indeterminate / pulsing progress.
    Indeterminate,
    /// `OSC 9;4;4[;<pct>]` — paused / warning state.
    Paused(Option<u8>),
}

impl ProgressState {
    /// Returns `true` when progress represents active in-flight work
    /// (`Normal` or `Indeterminate`).
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Normal(_) | Self::Indeterminate)
    }
}

/// Active project/toolchain environment reported via shell integration (`OSC 633;P;Env=...`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellEnv {
    /// Short human-readable label (e.g. `"venv:.venv"`, `"conda:ml"`, `"nix"`, `"direnv"`).
    pub label: Option<String>,
    /// Allowlisted environment variables exported by the active shell environment
    /// (`VIRTUAL_ENV`, `CONDA_PREFIX`, `CONDA_DEFAULT_ENV`, `IN_NIX_SHELL`, `DIRENV_DIR`).
    pub vars: BTreeMap<String, String>,
}

impl ShellEnv {
    pub fn is_empty(&self) -> bool {
        self.label.is_none() && self.vars.is_empty()
    }
}

/// Mouse pointer cursor shape requested by a terminal application via Kitty `OSC 22`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerShape {
    #[default]
    Default,
    Text,
    Pointer,
    Wait,
    Progress,
    Crosshair,
    Cell,
    Move,
    Grab,
    Grabbing,
    NotAllowed,
    NoDrop,
    Help,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ColResize,
    RowResize,
    AllScroll,
    ZoomIn,
    ZoomOut,
    Alias,
    Copy,
    VerticalText,
    ContextMenu,
    NResize,
    SResize,
    EResize,
    WResize,
    NeResize,
    NwResize,
    SeResize,
    SwResize,
}

impl PointerShape {
    /// Parses a CSS / Kitty `OSC 22` pointer shape name (empty string maps to `Default`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "" | "default" => Some(Self::Default),
            "text" => Some(Self::Text),
            "pointer" => Some(Self::Pointer),
            "wait" => Some(Self::Wait),
            "progress" => Some(Self::Progress),
            "crosshair" => Some(Self::Crosshair),
            "cell" => Some(Self::Cell),
            "move" => Some(Self::Move),
            "grab" => Some(Self::Grab),
            "grabbing" => Some(Self::Grabbing),
            "not-allowed" => Some(Self::NotAllowed),
            "no-drop" => Some(Self::NoDrop),
            "help" => Some(Self::Help),
            "ew-resize" => Some(Self::EwResize),
            "ns-resize" => Some(Self::NsResize),
            "nesw-resize" => Some(Self::NeswResize),
            "nwse-resize" => Some(Self::NwseResize),
            "col-resize" => Some(Self::ColResize),
            "row-resize" => Some(Self::RowResize),
            "all-scroll" => Some(Self::AllScroll),
            "zoom-in" => Some(Self::ZoomIn),
            "zoom-out" => Some(Self::ZoomOut),
            "alias" => Some(Self::Alias),
            "copy" => Some(Self::Copy),
            "vertical-text" => Some(Self::VerticalText),
            "context-menu" => Some(Self::ContextMenu),
            "n-resize" => Some(Self::NResize),
            "s-resize" => Some(Self::SResize),
            "e-resize" => Some(Self::EResize),
            "w-resize" => Some(Self::WResize),
            "ne-resize" => Some(Self::NeResize),
            "nw-resize" => Some(Self::NwResize),
            "se-resize" => Some(Self::SeResize),
            "sw-resize" => Some(Self::SwResize),
            _ => None,
        }
    }

    /// Canonical CSS / Kitty `OSC 22` name for this pointer shape.
    pub const fn as_name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Text => "text",
            Self::Pointer => "pointer",
            Self::Wait => "wait",
            Self::Progress => "progress",
            Self::Crosshair => "crosshair",
            Self::Cell => "cell",
            Self::Move => "move",
            Self::Grab => "grab",
            Self::Grabbing => "grabbing",
            Self::NotAllowed => "not-allowed",
            Self::NoDrop => "no-drop",
            Self::Help => "help",
            Self::EwResize => "ew-resize",
            Self::NsResize => "ns-resize",
            Self::NeswResize => "nesw-resize",
            Self::NwseResize => "nwse-resize",
            Self::ColResize => "col-resize",
            Self::RowResize => "row-resize",
            Self::AllScroll => "all-scroll",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
            Self::Alias => "alias",
            Self::Copy => "copy",
            Self::VerticalText => "vertical-text",
            Self::ContextMenu => "context-menu",
            Self::NResize => "n-resize",
            Self::SResize => "s-resize",
            Self::EResize => "e-resize",
            Self::WResize => "w-resize",
            Self::NeResize => "ne-resize",
            Self::NwResize => "nw-resize",
            Self::SeResize => "se-resize",
            Self::SwResize => "sw-resize",
        }
    }
}

/// Target clipboard buffer for Kitty `OSC 5522` rich clipboard operations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardLocation {
    #[default]
    Clipboard,
    Primary,
}

/// Rich MIME-typed clipboard request emitted via Kitty `OSC 5522`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichClipboardRequest {
    /// Application wrote MIME-typed bytes (e.g. `text/plain`, `text/html`, `image/png`) to clipboard.
    Write {
        location: ClipboardLocation,
        mime: String,
        data: Vec<u8>,
        id: Option<String>,
    },
    /// Application requested reading one of `mimes` (or `"."` to list available MIME types).
    Read {
        location: ClipboardLocation,
        mimes: Vec<String>,
        id: Option<String>,
    },
}

/// Attention request emitted via iTerm2 `OSC 1337;RequestAttention=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttentionRequest {
    /// Bounce/flash dock/taskbar until focused (`yes` / `start`).
    Start,
    /// Single brief bounce/flash (`once` / `fireworks`).
    Once,
    /// Cancel any active attention request (`no`).
    Cancel,
}

/// High-level events emitted by [`TerminalSession`](crate::TerminalSession) to all registered
/// observers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// The terminal grid or visual state changed (respecting Mode 2026 Synchronized Output).
    DidUpdate { generation: u64 },
    /// Window title changed via OSC 0 or OSC 2.
    TitleChanged(String),
    /// Current working directory reported via OSC 7.
    WorkingDirectoryChanged(String),
    /// Executed command line reported via shell integration (`OSC 633;E` or `OSC 133;C;cmdline=...`).
    CommandChanged(String),
    /// Progress indicator state changed via `OSC 9;4;<state>[;<progress>]`.
    ProgressChanged(ProgressState),
    /// Terminal bell (`BEL` / `0x07`) triggered.
    Bell,
    /// Semantic shell integration mark reported via OSC 133 (`A`/`B`/`C`/`D`).
    PromptEvent {
        mark: PromptMark,
        absolute_line: usize,
    },
    /// Application requested writing `text` to clipboard `selection` via OSC 52.
    ClipboardWrite { selection: String, text: String },
    /// Application requested reading clipboard `selection` via OSC 52 (`?`).
    ClipboardQuery { selection: String },
    /// Shell helper invoked a host action via `OSC 51;E;<verb>[;<args>...]`.
    ShellAction { verb: String, args: Vec<String> },
    /// Active project/toolchain environment changed via `OSC 633;P;Env=...`.
    ShellEnvChanged(ShellEnv),
    /// Desktop notification emitted via Kitty `OSC 99`.
    Notification(DesktopNotification),
    /// Request to dismiss an existing `OSC 99` desktop notification by `id`.
    NotificationClosed { id: String },
    /// Mouse pointer cursor shape changed via Kitty `OSC 22`.
    PointerShapeChanged(PointerShape),
    /// Rich MIME-typed clipboard request emitted via Kitty `OSC 5522`.
    RichClipboard(RichClipboardRequest),
    /// Custom user variable set via iTerm2 `OSC 1337;SetUserVar=<name>=<base64>`.
    UserVarChanged { name: String, value: String },
    /// Attention/bounce request emitted via iTerm2 `OSC 1337;RequestAttention=...`.
    AttentionRequested(AttentionRequest),
    /// Terminal grid dimensions changed.
    Resized { cols: usize, rows: usize },
    /// Underlying PTY child process exited with `exit_code` (negative = terminating signal on Unix).
    ProcessExited { exit_code: i32 },
}

/// Opaque RAII cancellation token returned by [`TerminalSession::add_observer`](crate::TerminalSession::add_observer).
/// Automatically unregisters the observer when dropped or when [`Self::cancel`] is called.
pub struct TerminalObservation {
    on_cancel: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl TerminalObservation {
    pub(crate) fn new(on_cancel: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_cancel: Mutex::new(Some(Box::new(on_cancel))),
        }
    }

    /// Explicitly unregisters the observer. Safe to call multiple times from any thread.
    pub fn cancel(&self) {
        let cb = self.on_cancel.lock().ok().and_then(|mut g| g.take());
        if let Some(f) = cb {
            f();
        }
    }
}

impl Drop for TerminalObservation {
    fn drop(&mut self) {
        self.cancel();
    }
}
