use std::collections::HashMap;

use gpui::Global;

/// Bundled Nerd Fonts symbols-only fallback family (see
/// `assets/fonts/SymbolsNerdFont-LICENSE.txt`). Placed after user-configured
/// `font-fallbacks` and ahead of [`platform_symbol_fallback_names`] so Private
/// Use Area icons (Starship, Powerlevel10k, eza, LazyVim, …) resolve cleanly
/// for every primary font instead of being hijacked by system PUA glyphs.
pub const BUNDLED_SYMBOL_FALLBACK_FONT: &str = "Symbols Nerd Font Mono";

/// Platform default symbol fallback families tried after the editor font and
/// bundled Nerd Font symbols for characters they lack.
///
/// gpui-ce 0.3's Parley text stack picks a last-resort face for many symbols
/// the bundled Lilex doesn't cover (`▾ ▸ ✕ ❯ ↵ ␟ ⇒` render as boxes) and an
/// emoji face for others (`▶ ⏸`), where CoreText used to find a monospace or
/// symbol font. Naming symbol-rich system families first restores that; a
/// family that isn't installed is skipped, and the platform fallback still
/// handles everything else (CJK, emoji).
fn platform_symbol_fallback_names() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["Menlo", "Apple Symbols"]
    } else if cfg!(windows) {
        &["Cascadia Mono", "Consolas", "Segoe UI Symbol"]
    } else {
        &[
            "DejaVu Sans Mono",
            "Noto Sans Symbols 2",
            "Noto Sans Symbols",
        ]
    }
}

/// Parse a string as a boolean. The single source of truth for which spellings
/// count as "true" (mirrors common Emacs truthiness). Used when a boolean option
/// is set from a *string* value, e.g. `(set-option "completion-auto" "true")`.
fn parse_bool(value: &str) -> bool {
    matches!(value, "true" | "t" | "yes" | "1" | "on")
}

/// A typed option value. Options are set from Scheme via `(set-option "name"
/// value)` where `value` may be a boolean, number, or string; the value is
/// coerced **once, at write time** to the option's declared type (see
/// [`option_kind`]) and stored as-is. Reads are then a direct typed lookup — no
/// per-read parsing.
#[derive(Debug, Clone)]
pub enum OptionValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A Scheme symbol (kept distinct from `Str` so it round-trips back to a
    /// symbol — hash keys written `'name` stay symbols on read).
    Symbol(String),
    /// A Scheme list — `(set-option "k" (list …))` stores it structurally and
    /// `(get-option "k")` returns the list. Elements recurse.
    List(Vec<OptionValue>),
    /// A Scheme hash — `(set-option "k" (hash 'a 1 …))`. Keys and values both
    /// recurse; iteration order is not preserved (hashes are unordered).
    Map(Vec<(OptionValue, OptionValue)>),
    /// A reference to an authinfo.gpg entry (`(secret-get host user)` with no
    /// callback). Only the reference is stored; `get-option` resolves it from
    /// the unlocked store on every read, so the secret itself never sits in
    /// the option table.
    Secret(crate::authinfo::SecretRef),
}

/// Compare an option value against a string literal — true only for the `Str`
/// variant. Keeps the command-queue tests able to write `v == "false"`.
impl PartialEq<&str> for OptionValue {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, OptionValue::Str(s) if s.as_str() == *other)
    }
}

impl OptionValue {
    /// Interpret the value as a boolean, loosely: native booleans pass through,
    /// numbers are truthy when non-zero, and strings use [`parse_bool`]. Used by
    /// other stringly-or-natively-typed setters (e.g. `set-search-option`).
    pub fn truthy(&self) -> bool {
        match self {
            OptionValue::Bool(b) => *b,
            OptionValue::Int(i) => *i != 0,
            OptionValue::Float(f) => *f != 0.0,
            OptionValue::Str(s) | OptionValue::Symbol(s) => parse_bool(s),
            OptionValue::List(v) => !v.is_empty(),
            OptionValue::Map(m) => !m.is_empty(),
            OptionValue::Secret(_) => true,
        }
    }

    /// Interpret the value as a non-negative integer, accepting a native number
    /// or a numeric string. `None` if it isn't one.
    pub fn as_usize(&self) -> Option<usize> {
        match self {
            OptionValue::Int(i) if *i >= 0 => Some(*i as usize),
            OptionValue::Float(f) if *f >= 0.0 => Some(*f as usize),
            OptionValue::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
}

/// The `cursor-style` option: the cursor's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    /// A character-wide block (Zed-style).
    Block,
    /// A `cursor-width`-px bar.
    Bar,
    /// A block in evil Normal/Visual, otherwise a bar.
    Auto,
}

/// The `completion-style` option: where completion candidates are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionStyle {
    /// An in-buffer popup (corfu-style overlay).
    Popup,
    /// The minibuffer.
    Minibuffer,
}

/// The `line-numbers-style` option: how line numbers in the gutter are numbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineNumbersStyle {
    /// 1-based absolute buffer line numbers (default).
    Absolute,
    /// Distance from the cursor line (0 on the cursor line).
    Relative,
    /// Absolute line number on the cursor line, relative distance on all others.
    Hybrid,
}

/// The `mode-line-position` option: where the buffer status/mode bar sits.
/// Always shown in exactly one position (`Top` by default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModeLinePosition {
    /// Per-pane top title bar carrying mode-line info and split buttons (default).
    #[default]
    Top,
    /// Classic Emacs-style status bar at the bottom of the frame.
    Bottom,
}

impl ModeLinePosition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }
}

/// The `menu-bar-style` option: how the in-window application menu is presented
/// on Windows and Linux (macOS always uses the OS global menu bar).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MenuBarStyle {
    /// Compact hamburger menu button in the title bar with cascading submenus (default).
    #[default]
    Compact,
    /// Traditional horizontal menu bar in a dedicated slim strip below the title bar.
    Classic,
}

impl MenuBarStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Classic => "classic",
        }
    }
}

/// The `file-explorer` option: which file tree opens for `Cmd+B` / `Cmd+Shift+E`
/// and **View → Toggle File Explorer**.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileExplorerStyle {
    /// Modern docked, resizable native GPUI file tree sidebar (default).
    #[default]
    Native,
    /// Classic Emacs `dired-sidebar` special buffer.
    DiredSidebar,
}

/// The `file-explorer-position` option: which side of the workspace the native
/// file tree explorer docks to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileExplorerPosition {
    #[default]
    Left,
    Right,
}

/// The declared type of an option (the family it belongs to). Per-mode options
/// like `line-numbers:dired-sidebar-mode` take their type from the base name.
#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int,
    Float,
    Str,
    List,
}

/// An option's default — the value its getter returns while it is unset (or
/// was set to something that couldn't be coerced). Its variant is also the
/// option's declared type.
#[derive(Clone, Copy)]
enum DefaultValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'static str),
    List,
}

/// One known option: its user-facing name, default (and so declared type),
/// and (for numbers) the bounds enforced at write time. The single source of
/// truth — [`KNOWN_OPTIONS`], [`option_kind`] and the [`Settings`] getters'
/// defaults all derive from it.
struct OptionSpec {
    name: &'static str,
    default: DefaultValue,
    min: Option<f64>,
    max: Option<f64>,
}

impl OptionSpec {
    fn kind(&self) -> Kind {
        match self.default {
            DefaultValue::Bool(_) => Kind::Bool,
            DefaultValue::Int(_) => Kind::Int,
            DefaultValue::Float(_) => Kind::Float,
            DefaultValue::Str(_) => Kind::Str,
            DefaultValue::List => Kind::List,
        }
    }
}

const fn flag(name: &'static str, default: bool) -> OptionSpec {
    OptionSpec {
        name,
        default: DefaultValue::Bool(default),
        min: None,
        max: None,
    }
}

const fn int(name: &'static str, default: i64, min: Option<f64>, max: Option<f64>) -> OptionSpec {
    OptionSpec {
        name,
        default: DefaultValue::Int(default),
        min,
        max,
    }
}

const fn float(name: &'static str, default: f64, min: Option<f64>, max: Option<f64>) -> OptionSpec {
    OptionSpec {
        name,
        default: DefaultValue::Float(default),
        min,
        max,
    }
}

const fn text(name: &'static str, default: &'static str) -> OptionSpec {
    OptionSpec {
        name,
        default: DefaultValue::Str(default),
        min: None,
        max: None,
    }
}

const fn list(name: &'static str) -> OptionSpec {
    OptionSpec {
        name,
        default: DefaultValue::List,
        min: None,
        max: None,
    }
}

/// Every option key Rust knows about, with its default, type and bounds.
/// Scheme-only options (stored verbatim) aren't listed — Rust doesn't know
/// their names ahead of time.
const OPTIONS: &[OptionSpec] = &[
    // Zero/negative sizes would divide by zero in the renderer's row math.
    float("font-size", 15.0, Some(4.0), None),
    float("line-height", 22.0, Some(4.0), None),
    float("helm-height", 0.5, Some(0.1), Some(0.95)),
    float("cursor-width", 2.0, Some(1.0), None),
    float("divider-width", 1.0, Some(1.0), None),
    float("cursor-blink-interval", 530.0, Some(60.0), None),
    float("helm-bevel-top", 1.0, Some(0.0), None),
    float("helm-bevel-right", 1.0, Some(0.0), None),
    float("helm-bevel-bottom", 1.0, Some(0.0), None),
    float("helm-bevel-left", 1.0, Some(0.0), None),
    int("tab-width", 4, Some(0.0), None),
    flag("indent-tabs-mode", false),
    int("scroll-margin", 0, Some(0.0), Some(50.0)),
    int("hscroll-margin", 1, Some(0.0), Some(50.0)),
    int("fill-column", 80, Some(1.0), Some(1000.0)),
    flag("fill-column-indicator", false),
    flag("require-final-newline", false),
    flag("delete-trailing-whitespace-on-save", false),
    int("completion-auto-prefix", 1, Some(0.0), None),
    int("completion-max-rows", 10, Some(1.0), None),
    text("completion-style", "popup"),
    text("completion-trigger-chars", "."),
    flag("completion-case-insensitive", false),
    flag("completion-fuzzy", false),
    int("lsp-live-debounce-ms", 300, Some(0.0), Some(10_000.0)),
    text("indent-after", ""),
    text("align-after", ""),
    text("cursor-style", "block"),
    text("font-family", "Lilex"),
    text("font-fallbacks", ""),
    text("terminal-font-family", ""),
    float("terminal-font-size", 0.0, Some(0.0), Some(128.0)),
    float("terminal-line-height", 0.0, Some(0.0), Some(200.0)),
    text("terminal-passthrough-keys", "alt-x alt-:"),
    flag("show-welcome-screen", true),
    text("startup-buffer", "empty"),
    text("prose-image-dir", "assets"),
    list("new-buffer-menu"),
    flag("restore-last-opened-files", false),
    text("split-action", "term"),
    flag("completion-auto", true),
    flag("completion-show-detail", true),
    flag("completion-show-kind", true),
    flag("completion-capf", true),
    flag("cursor-blink", true),
    flag("scroll-bar", true),
    text("mode-line-position", "top"),
    text("menu-bar-style", "compact"),
    text("file-explorer", "native"),
    text("file-explorer-position", "left"),
    flag("file-explorer-show-hidden", true),
    flag("buffer-bevel", false),
    flag("liquid-glass", true),
    float("title-bar-opacity", -1.0, Some(0.0), Some(1.0)),
    flag("diagnostics-gutter", true),
    flag("magit-gutter", true),
    float("magit-gutter-width", 2.0, Some(1.0), Some(8.0)),
    flag("magit-gutter-deleted", true),
    text("magit-display-mode", "split-right"),
    flag("lsp-log-on-start", false),
    flag("winner-mode", true),
    flag("auto-update", true),
    flag("notify-on-finish", true),
    flag("helm-fuzzy", true),
    flag("line-numbers", true),
    text("line-numbers-style", "absolute"),
    flag("hl-line", false),
    flag("cursor-visible", true),
    flag("word-wrap", true),
    flag("auto-revert", false),
    flag("make-backup-files", true),
    text("backup-directory", ""),
    flag("create-lockfiles", false),
    flag("electric-indent", true),
    flag("show-paren", true),
    flag("mcp-server", false),
    int("mcp-server-port", 7811, Some(1.0), Some(65535.0)),
    text("mcp-server-token", ""),
    text("multiplexer-transport", "tailscale"),
    text("multiplexer-hostname", ""),
    text(
        "multiplexer-control-url",
        "https://controlplane.tailscale.com",
    ),
    flag("multiplexer-ephemeral", false),
    text("multiplexer-auth-policy", "owner-only"),
    text("multiplexer-terminal-resize-policy", "active"),
    int(
        "multiplexer-local-https-port",
        7820,
        Some(1.0),
        Some(65535.0),
    ),
    text("multiplexer-exclude-patterns", ""),
    flag("multiplexer-auto-start", false),
    flag("multiplexer-auto-reconnect", false),
    flag("terminal-shell-integration", true),
    flag("terminal-auto-editor", true),
    flag("terminal-click-to-move-cursor", true),
    int("terminal-notify-min-seconds", 10, Some(0.0), Some(3600.0)),
    text("terminal-clipboard-policy", "write-only"),
    flag("terminal-prompt-gutter", false),
    int("terminal-scrollback", 10_000, Some(0.0), Some(1_000_000.0)),
    text("terminal-shell", ""),
    flag("terminal-login-shell", true),
    text("terminal-term", "xterm-256color"),
    text("terminal-cursor-style", "block"),
    flag("terminal-bold-is-bright", false),
    flag("server", true),
];

/// `a == b`, usable in a `const` context.
const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The [`OPTIONS`] entry for `name`. The getters resolve theirs in a `const`
/// block, so a getter naming an unknown option fails to compile.
const fn spec(name: &str) -> &'static OptionSpec {
    let mut i = 0;
    while i < OPTIONS.len() {
        if str_eq(OPTIONS[i].name, name) {
            return &OPTIONS[i];
        }
        i += 1;
    }
    panic!("not in OPTIONS")
}

/// The names in [`OPTIONS`], as a const array so [`KNOWN_OPTIONS`] keeps its
/// `&[&str]` shape without a second hand-maintained list.
const fn option_names() -> [&'static str; OPTIONS.len()] {
    let mut out = [""; OPTIONS.len()];
    let mut i = 0;
    while i < OPTIONS.len() {
        out[i] = OPTIONS[i].name;
        i += 1;
    }
    out
}

/// Every option key Rust knows about — exposed to Scheme as `(option-list)` so
/// `helm-apropos` can surface options (e.g. searching "font" finds `font-size`)
/// alongside functions and variables. Derived from [`OPTIONS`].
pub const KNOWN_OPTIONS: &[&str] = &option_names();

/// Type + numeric bounds for a known option, looked up by its base name (the
/// part before any `:mode` suffix). `None` means the option is unknown to Rust —
/// it is stored verbatim so Scheme-only options still round-trip. A linear scan
/// of [`OPTIONS`] (cold path: options are only set from Scheme).
fn option_kind(key: &str) -> Option<(Kind, Option<f64>, Option<f64>)> {
    // Per-mode options (`base:mode`) carry their type in the base name.
    let base = key.split(':').next().unwrap_or(key);
    OPTIONS
        .iter()
        .find(|spec| spec.name == base)
        .map(|spec| (spec.kind(), spec.min, spec.max))
}

/// `spec`'s default as a `usize` (an integer option).
fn spec_usize(spec: &OptionSpec) -> usize {
    match spec.default {
        DefaultValue::Int(i) => i as usize,
        _ => unreachable!("{} is not an integer option", spec.name),
    }
}

/// `spec`'s default as a `bool` (a boolean option).
fn spec_bool(spec: &OptionSpec) -> bool {
    match spec.default {
        DefaultValue::Bool(b) => b,
        _ => unreachable!("{} is not a boolean option", spec.name),
    }
}

/// Coerce a raw value (as supplied to `set-option`) to `kind`, applying the
/// `min`/`max` bounds to numbers. Returns `None` if the raw value can't sensibly
/// become that type (e.g. `"abc"` for an integer) — the caller then leaves the
/// option unset so its default applies.
fn coerce(
    kind: Kind,
    min: Option<f64>,
    max: Option<f64>,
    raw: &OptionValue,
) -> Option<OptionValue> {
    // NaN / ±inf never make a usable number: reject them (the option keeps
    // its default) rather than letting them reach the renderer.
    let clamp = |mut x: f64| -> Option<f64> {
        if !x.is_finite() {
            return None;
        }
        if let Some(lo) = min {
            x = x.max(lo);
        }
        if let Some(hi) = max {
            x = x.min(hi);
        }
        Some(x)
    };
    Some(match kind {
        Kind::Bool => OptionValue::Bool(match raw {
            OptionValue::Bool(b) => *b,
            OptionValue::Int(i) => *i != 0,
            OptionValue::Str(s) => parse_bool(s),
            _ => return None,
        }),
        Kind::Int => OptionValue::Int(clamp(match raw {
            OptionValue::Int(i) => *i as f64,
            OptionValue::Float(f) => *f,
            OptionValue::Str(s) => s.trim().parse::<f64>().ok()?,
            _ => return None,
        })? as i64),
        Kind::Float => OptionValue::Float(clamp(match raw {
            OptionValue::Float(f) => *f,
            OptionValue::Int(i) => *i as f64,
            OptionValue::Str(s) => s.trim().parse::<f64>().ok()?,
            _ => return None,
        })?),
        Kind::Str => OptionValue::Str(match raw {
            OptionValue::Str(s) => crate::util::trim_trailing_line_breaks(s).to_string(),
            OptionValue::Bool(b) => b.to_string(),
            OptionValue::Int(i) => i.to_string(),
            OptionValue::Float(f) => f.to_string(),
            // A symbol coerces to its text; a list/hash can't sensibly become a
            // scalar string option — drop it (keep the default).
            OptionValue::Symbol(s) => crate::util::trim_trailing_line_breaks(s).to_string(),
            _ => return None,
        }),
        Kind::List => match raw {
            OptionValue::List(items) => OptionValue::List(items.clone()),
            _ => return None,
        },
    })
}

/// User-tunable options, set from Scheme via `(set-option "name" value)` and read
/// by the renderer / commands. Each value is coerced to the option's declared
/// type when it is set ([`Settings::set`]) and stored typed, so the read-side
/// getters are plain lookups. Unknown option names are stored verbatim.
///
/// Held as a GPUI global (like [`crate::theme::Theme`]); the typed getters fall
/// back to each option's [`OPTIONS`] default while it is unset.
#[derive(Default)]
pub struct Settings {
    values: HashMap<String, OptionValue>,
}

impl Global for Settings {}

impl Settings {
    /// A clone of the currently-set option values, for publishing to the script
    /// engine so Scheme can read them via `(get-option …)`.
    pub fn snapshot(&self) -> HashMap<String, OptionValue> {
        self.values.clone()
    }

    /// Raw stored value for an option key (including plugin-defined options),
    /// or `None` if it has not been explicitly set.
    pub fn get_raw(&self, key: &str) -> Option<&OptionValue> {
        self.values.get(key)
    }

    /// User-configured Scheme list for the title-bar `+` hold-click menu
    /// (`new-buffer-menu`), or `None` when unset (built-in default).
    pub fn new_buffer_menu_raw(&self) -> Option<&[OptionValue]> {
        match self.values.get("new-buffer-menu") {
            Some(OptionValue::List(items)) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Set an option, coercing the raw value to the option's declared type. A
    /// value that can't be coerced is dropped (the option keeps its default); an
    /// unknown option name is stored as-is.
    pub fn set(&mut self, key: String, value: OptionValue) {
        // Legacy boolean aliases mapped onto `mode-line-position` so the bar
        // is always shown in exactly one position (`"top"` or `"bottom"`).
        match key.as_str() {
            "buffer-header" => {
                if let Some(OptionValue::Bool(on)) = coerce(Kind::Bool, None, None, &value) {
                    let pos = if on { "top" } else { "bottom" };
                    self.values.insert(
                        "mode-line-position".to_string(),
                        OptionValue::Str(pos.into()),
                    );
                }
                return;
            }
            "mode-line" => {
                if let Some(OptionValue::Bool(on)) = coerce(Kind::Bool, None, None, &value) {
                    let pos = if on { "bottom" } else { "top" };
                    self.values.insert(
                        "mode-line-position".to_string(),
                        OptionValue::Str(pos.into()),
                    );
                }
                return;
            }
            "title-bar-opacity" => {
                let clear = match &value {
                    OptionValue::Bool(false) => true,
                    OptionValue::Str(s) | OptionValue::Symbol(s) => matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "" | "auto" | "default" | "none"
                    ),
                    _ => false,
                };
                if clear {
                    self.values.remove(&key);
                    return;
                }
            }
            _ => {}
        }
        let stored = match option_kind(&key) {
            Some((kind, min, max)) => match coerce(kind, min, max, &value) {
                Some(v) => v,
                None => return,
            },
            None => match value {
                OptionValue::Str(s) => {
                    OptionValue::Str(crate::util::trim_trailing_line_breaks(&s).to_string())
                }
                other => other,
            },
        };
        self.values.insert(key, stored);
    }

    /// Remove an explicitly set option so it falls back to its built-in Rust
    /// default.
    pub fn remove(&mut self, key: &str) {
        self.values.remove(key);
    }

    fn f32_of(&self, spec: &OptionSpec) -> f32 {
        match self.values.get(spec.name) {
            Some(OptionValue::Float(f)) => *f as f32,
            Some(OptionValue::Int(i)) => *i as f32,
            _ => match spec.default {
                DefaultValue::Float(f) => f as f32,
                _ => unreachable!("{} is not a float option", spec.name),
            },
        }
    }

    fn usize_of(&self, spec: &OptionSpec) -> usize {
        self.values
            .get(spec.name)
            .and_then(OptionValue::as_usize)
            .unwrap_or_else(|| spec_usize(spec))
    }

    fn bool_of(&self, spec: &OptionSpec) -> bool {
        match self.values.get(spec.name) {
            Some(OptionValue::Bool(b)) => *b,
            _ => spec_bool(spec),
        }
    }

    fn str_of(&self, spec: &OptionSpec) -> &str {
        match self.values.get(spec.name) {
            Some(OptionValue::Str(s)) => s.as_str(),
            _ => match spec.default {
                DefaultValue::Str(s) => s,
                _ => unreachable!("{} is not a string option", spec.name),
            },
        }
    }

    /// Resolve a *per-major-mode* boolean option: a `base:<mode>` value, if set,
    /// overrides the global `base`, whose own fallback is `default`. Used for
    /// options like line numbers and hl-line that a specific mode can flip
    /// without changing the default.
    fn bool_per_mode(&self, base: &OptionSpec, mode: Option<&str>, default: bool) -> bool {
        mode.and_then(|m| match self.values.get(&format!("{}:{m}", base.name)) {
            Some(OptionValue::Bool(b)) => Some(*b),
            _ => None,
        })
        .unwrap_or_else(|| match self.values.get(base.name) {
            Some(OptionValue::Bool(b)) => *b,
            _ => default,
        })
    }

    /// Resolve a *per-major-mode* unsigned-int option: a `base:<mode>` value, if
    /// set, overrides the global `base`. `Settings::set` coerces `base:<mode>` to
    /// the base's declared type (via [`option_kind`], which strips the `:mode`
    /// suffix), so for a registered base like `tab-width` the value is already an
    /// `Int`; [`OptionValue::as_usize`] still accepts the string form
    /// defensively.
    fn usize_per_mode(&self, base: &OptionSpec, mode: Option<&str>) -> usize {
        mode.and_then(|m| self.values.get(&format!("{}:{m}", base.name)))
            .and_then(OptionValue::as_usize)
            .unwrap_or_else(|| self.usize_of(base))
    }

    /// Resolve a *per-major-mode* string option: a `base:<mode>` value, if set,
    /// overrides the global `base`. Returns an owned `String` since it may come
    /// from either the mode key or the base.
    fn str_per_mode(&self, base: &OptionSpec, mode: Option<&str>) -> String {
        mode.and_then(|m| match self.values.get(&format!("{}:{m}", base.name)) {
            Some(OptionValue::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| self.str_of(base).to_string())
    }
}

macro_rules! option_getters {
    ($($(#[$meta:meta])* $name:ident : $kind:ident ($key:literal);)*) => {
        $(
            option_getters!(@one $(#[$meta])* $name : $kind ($key));
        )*
    };
    (@one $(#[$meta:meta])* $name:ident : bool ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self) -> bool {
            self.bool_of(const { spec($key) })
        }
    };
    (@one $(#[$meta:meta])* $name:ident : f32 ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self) -> f32 {
            self.f32_of(const { spec($key) })
        }
    };
    (@one $(#[$meta:meta])* $name:ident : usize ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self) -> usize {
            self.usize_of(const { spec($key) })
        }
    };
    (@one $(#[$meta:meta])* $name:ident : str ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self) -> &str {
            self.str_of(const { spec($key) })
        }
    };
    (@one $(#[$meta:meta])* $name:ident : bool_per_mode ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self, mode: Option<&str>) -> bool {
            const SPEC: &OptionSpec = spec($key);
            self.bool_per_mode(SPEC, mode, spec_bool(SPEC))
        }
    };
    (@one $(#[$meta:meta])* $name:ident : usize_per_mode ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self, mode: Option<&str>) -> usize {
            self.usize_per_mode(const { spec($key) }, mode)
        }
    };
    (@one $(#[$meta:meta])* $name:ident : str_per_mode ($key:literal)) => {
        $(#[$meta])*
        pub fn $name(&self, mode: Option<&str>) -> String {
            self.str_per_mode(const { spec($key) }, mode)
        }
    };
}

impl Settings {
    option_getters! {
        /// Editor font family.
        font_family: str("font-family");
        /// Editor font size in pixels.
        font_size: f32("font-size");
        /// Line height in pixels.
        line_height: f32("line-height");
        /// Spaces per indentation step.
        tab_width: usize("tab-width");
        /// Per-language indent step (`tab-width:<mode>`).
        tab_width_for: usize_per_mode("tab-width");
        /// Extra completion trigger characters for a language.
        completion_trigger_chars: str_per_mode("completion-trigger-chars");
        /// Trailing tokens that indent the next line one step deeper.
        indent_after: str_per_mode("indent-after");
        /// Trailing tokens that align the next line to the current line's column.
        align_after: str_per_mode("align-after");
        /// Emacs `electric-indent-mode`.
        electric_indent: bool("electric-indent");
        /// Chords that a focused terminal hands to the editor instead of the shell.
        terminal_passthrough_keys: str("terminal-passthrough-keys");
        /// Whether the completion popup appears automatically as you type.
        completion_auto: bool("completion-auto");
        /// Minimum prefix length before auto-completion triggers.
        completion_auto_prefix: usize("completion-auto-prefix");
        /// Maximum candidate rows shown in the completion popup.
        completion_max_rows: usize("completion-max-rows");
        /// Show the signature / type detail next to each completion candidate.
        completion_show_detail: bool("completion-show-detail");
        /// Show the kind tag (`fn`, `var`, …) for each completion candidate.
        completion_show_kind: bool("completion-show-kind");
        /// Whether `completion-at-point` consults Scheme CAPFs before LSP.
        completion_capf: bool("completion-capf");
        /// Height of the Helm panel as a fraction of the window.
        helm_height: f32("helm-height");
        /// Bar-cursor width in pixels.
        cursor_width: f32("cursor-width");
        /// Whether the cursor blinks.
        cursor_blink: bool("cursor-blink");
        /// Whether winner-mode records window layouts.
        winner_mode: bool("winner-mode");
        /// Per-major-mode line-number gutter toggle (`line-numbers[:<mode>]`).
        line_numbers_for: bool_per_mode("line-numbers");
        /// Per-major-mode indent with tabs instead of spaces (`indent-tabs-mode[:<mode>]`).
        indent_tabs_mode_for: bool_per_mode("indent-tabs-mode");
        /// Vertical cursor scroll margin in visual lines (`scroll-margin`).
        scroll_margin: usize("scroll-margin");
        /// Horizontal cursor scroll margin in characters when word-wrap is off (`hscroll-margin`).
        hscroll_margin: usize("hscroll-margin");
        /// Per-major-mode fill column (`fill-column[:<mode>]`).
        fill_column_for: usize_per_mode("fill-column");
        /// Per-major-mode vertical column ruler at `fill-column` (`fill-column-indicator[:<mode>]`).
        fill_column_indicator_for: bool_per_mode("fill-column-indicator");
        /// Per-major-mode ensure non-empty text files end with `\n` on save (`require-final-newline[:<mode>]`).
        require_final_newline_for: bool_per_mode("require-final-newline");
        /// Per-major-mode strip trailing spaces/tabs before saving (`delete-trailing-whitespace-on-save[:<mode>]`).
        delete_trailing_whitespace_on_save_for: bool_per_mode("delete-trailing-whitespace-on-save");
        /// Whether completion popup filtering ignores case (`completion-case-insensitive`).
        completion_case_insensitive: bool("completion-case-insensitive");
        /// Whether completion popup filtering uses nucleo fuzzy matching (`completion-fuzzy`).
        completion_fuzzy: bool("completion-fuzzy");
        /// Comma-separated user fallback font families tried before platform symbol fallbacks.
        font_fallbacks_raw: str("font-fallbacks");
        /// Independent font family for embedded terminals (empty = inherit `font-family`).
        terminal_font_family: str("terminal-font-family");
        /// Independent font size (px) for embedded terminals (`0` = inherit `font-size`).
        terminal_font_size: f32("terminal-font-size");
        /// Independent line height (px) for embedded terminals (`0` = inherit `line-height`).
        terminal_line_height: f32("terminal-line-height");
        /// Per-major-mode current-line highlight (`hl-line[:<mode>]`).
        hl_line_for: bool_per_mode("hl-line");
        /// Per-major-mode cursor visibility (`cursor-visible[:<mode>]`).
        cursor_visible_for: bool_per_mode("cursor-visible");
        /// Show a scroll bar on the right edge of each pane.
        scroll_bar: bool("scroll-bar");
        /// Frame buffer panes, Helm, and minibuffer panels as rounded,
        /// beveled cards over the window chrome. Off by default (flat panes
        /// and panels with a 1px hairline divider).
        buffer_bevel: bool("buffer-bevel");
        /// Cross-platform Liquid Glass styling: translucent window chrome,
        /// GPU backdrop-blurred floating overlays, and specular rim highlights.
        liquid_glass: bool("liquid-glass");
        /// Per-major-mode soft-wrap toggle (`word-wrap[:<mode>]`).
        word_wrap_for: bool_per_mode("word-wrap");
        /// Show colored LSP diagnostic dots in the line-number gutter.
        diagnostics_gutter: bool("diagnostics-gutter");
        /// Show working-tree-vs-HEAD change bars in the line-number gutter.
        magit_gutter: bool("magit-gutter");
        /// Width (px) of a git-gutter change bar.
        magit_gutter_width: f32("magit-gutter-width");
        /// Whether the git-gutter draws a wedge for deleted lines.
        magit_gutter_deleted: bool("magit-gutter-deleted");
        /// Where `magit-status` displays `*magit*` ("split-right", "split-below",
        /// "other-window", or "same-window").
        magit_display_mode: str("magit-display-mode");
        /// Pop open `*lsp-log*` when an external language server starts.
        lsp_log_on_start: bool("lsp-log-on-start");
        /// Show the welcome screen when launching with no files or restored session.
        show_welcome_screen: bool("show-welcome-screen");
        /// Default buffer type for new tabs/buffers, and for empty launches when
        /// `show-welcome-screen` is off.
        startup_buffer: str("startup-buffer");
        /// Subdirectory beside a saved Writer (`prose-mode`) document where
        /// uploaded or relocated images are placed (default `"assets"`).
        prose_image_dir: str("prose-image-dir");
        /// Restore previously opened file buffers, terminals, and window layout on launch (off by default).
        restore_last_opened_files: bool("restore-last-opened-files");
        /// Whether Macros checks macros.dev for a newer release at launch.
        auto_update: bool("auto-update");
        /// Send an OS notification banner when an unfocused buffer finishes
        /// processing while the Macros window is inactive.
        notify_on_finish: bool("notify-on-finish");
        /// Width (px) of the line dividing split windows.
        divider_width: f32("divider-width");
        /// Helm matching: fuzzy (nucleo) vs plain substring.
        helm_fuzzy: bool("helm-fuzzy");
        /// Emacs `global-auto-revert-mode`.
        auto_revert: bool("auto-revert");
        /// Emacs `make-backup-files`.
        make_backup_files: bool("make-backup-files");
        /// Emacs `create-lockfiles`.
        create_lockfiles: bool("create-lockfiles");
        /// Whether the local MCP server is enabled.
        mcp_server: bool("mcp-server");
        /// Whether the edit server (`macros --client`) is enabled.
        server: bool("server");
    }

    /// Explicit title-bar / outer window chrome opacity override in `0.0..=1.0`,
    /// or `None` when unset (uses the platform/theme Liquid Glass default).
    pub fn title_bar_opacity(&self) -> Option<f32> {
        match self.values.get("title-bar-opacity") {
            Some(OptionValue::Float(f)) => Some((*f as f32).clamp(0.0, 1.0)),
            Some(OptionValue::Int(i)) => Some((*i as f32).clamp(0.0, 1.0)),
            _ => None,
        }
    }
}

#[cfg(test)]
impl Settings {
    option_getters! {
        /// Debounce delay in ms for live LSP inlay hints / semantic tokens (`lsp-live-debounce-ms`).
        lsp_live_debounce_ms: usize("lsp-live-debounce-ms");
    }
}

#[allow(dead_code)]
impl Settings {
    option_getters! {
        /// Legacy Helm bevel edge widths (px) per side; kept for config backwards compatibility.
        helm_bevel_top: f32("helm-bevel-top");
        helm_bevel_right: f32("helm-bevel-right");
        helm_bevel_bottom: f32("helm-bevel-bottom");
        helm_bevel_left: f32("helm-bevel-left");
    }
}

impl Settings {
    option_getters! {
        /// Multiplexer transport backend (`"tailscale"` or `"local-https"`).
        multiplexer_transport: str("multiplexer-transport");
        /// Multiplexer Tailscale device hostname override (empty = default `macros-<host>`).
        multiplexer_hostname: str("multiplexer-hostname");
        /// Multiplexer Tailscale control plane URL (default `https://controlplane.tailscale.com`).
        multiplexer_control_url: str("multiplexer-control-url");
        /// Whether the registered Tailscale device is ephemeral.
        multiplexer_ephemeral: bool("multiplexer-ephemeral");
        /// Multiplexer authorization policy (`"owner-only"`, `"tailnet-allowlist"`, `"token"`).
        multiplexer_auth_policy: str("multiplexer-auth-policy");
        /// Multiplexer terminal resize policy (`"active"`, `"smallest"`, `"host"`).
        multiplexer_terminal_resize_policy: str("multiplexer-terminal-resize-policy");
        /// Local HTTPS port for `multiplexer-transport = "local-https"`.
        multiplexer_local_https_port: usize("multiplexer-local-https-port");
        /// Extra comma-separated glob patterns excluded from multiplexer sharing.
        multiplexer_exclude_patterns: str("multiplexer-exclude-patterns");
        /// Automatically start hosting the buffer multiplexer on GUI launch.
        multiplexer_auto_start: bool("multiplexer-auto-start");
        /// Automatically reconnect to saved remote multiplexer hosts on GUI launch.
        multiplexer_auto_reconnect: bool("multiplexer-auto-reconnect");
        /// Inject automatic zsh/bash/fish/pwsh/nu shell integration into terminals.
        terminal_shell_integration: bool("terminal-shell-integration");
        /// Automatically set `EDITOR`, `VISUAL`, and `GIT_EDITOR` to `macros --client` inside terminals.
        terminal_auto_editor: bool("terminal-auto-editor");
        /// Click inside the active shell prompt input region (`OSC 133;B`) to reposition the shell cursor.
        terminal_click_to_move_cursor: bool("terminal-click-to-move-cursor");
        /// Minimum shell command duration (seconds) before an unfocused terminal notifies on completion (`0` = always).
        terminal_notify_min_seconds: usize("terminal-notify-min-seconds");
        /// OSC 52 terminal clipboard policy (`"write-only"`, `"allow"`, or `"deny"`).
        terminal_clipboard_policy: str("terminal-clipboard-policy");
        /// Show OSC 133 command status indicators in a narrow terminal gutter (off by default).
        terminal_prompt_gutter: bool("terminal-prompt-gutter");
        /// Maximum scrollback history lines kept per terminal (0..=1_000_000).
        terminal_scrollback: usize("terminal-scrollback");
        /// Shell executable override for new terminals (empty = OS default `$SHELL`).
        terminal_shell: str("terminal-shell");
        /// Launch the terminal shell as a login shell (`-l` on Unix).
        terminal_login_shell: bool("terminal-login-shell");
        /// Value of the `TERM` environment variable for embedded terminals.
        terminal_term: str("terminal-term");
        /// Default terminal cursor shape (`"block"`, `"bar"`, or `"underline"`).
        terminal_cursor_style: str("terminal-cursor-style");
        /// Render bold text using ANSI colors 0..=7 with bright variants 8..=15.
        terminal_bold_is_bright: bool("terminal-bold-is-bright");
    }
}

impl Settings {
    /// Ordered fallback font family names: any user-configured `font-fallbacks`
    /// (comma-separated, trimmed, non-empty) prepended ahead of the bundled
    /// [`BUNDLED_SYMBOL_FALLBACK_FONT`] and platform symbol fallbacks,
    /// deduplicated while preserving order.
    pub fn font_fallback_families(&self) -> Vec<String> {
        let mut out = Vec::new();
        for family in self.font_fallbacks_raw().split(',') {
            let trimmed = family.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        if !out
            .iter()
            .any(|existing| existing == BUNDLED_SYMBOL_FALLBACK_FONT)
        {
            out.push(BUNDLED_SYMBOL_FALLBACK_FONT.to_string());
        }
        for &platform in platform_symbol_fallback_names() {
            if !out.iter().any(|existing| existing == platform) {
                out.push(platform.to_string());
            }
        }
        out
    }

    /// Resolved [`gpui::FontFallbacks`] combining `font-fallbacks` and platform
    /// symbol fallbacks.
    pub fn font_fallbacks(&self) -> gpui::FontFallbacks {
        gpui::FontFallbacks::from_fonts(self.font_fallback_families())
    }

    /// The editor font: [`Self::font_family`] plus [`Self::font_fallbacks`]. Build
    /// every editor/UI font from this rather than `gpui::font(family)`.
    pub fn font(&self) -> gpui::Font {
        let mut font = gpui::font(self.font_family().to_string());
        font.fallbacks = Some(self.font_fallbacks());
        font
    }

    /// The embedded terminal font: [`Self::terminal_font_family`] if non-empty,
    /// otherwise [`Self::font_family`], with [`Self::font_fallbacks`].
    pub fn terminal_font(&self) -> gpui::Font {
        let family = self.terminal_font_family().trim();
        let family = if family.is_empty() {
            self.font_family()
        } else {
            family
        };
        let mut font = gpui::font(family.to_string());
        font.fallbacks = Some(self.font_fallbacks());
        font
    }

    /// Terminal font size in pixels: `terminal-font-size` when `>= 4.0`, else
    /// `fallback` (the active editor font size, including zoom).
    pub fn effective_terminal_font_size(&self, fallback: f32) -> f32 {
        let custom = self.terminal_font_size();
        if custom >= 4.0 { custom } else { fallback }
    }

    /// Terminal line height in pixels: `terminal-line-height` when `>= 4.0`, else
    /// `fallback` (the active editor line height, including zoom).
    pub fn effective_terminal_line_height(&self, fallback: f32) -> f32 {
        let custom = self.terminal_line_height();
        if custom >= 4.0 { custom } else { fallback }
    }

    /// Per-major-mode line-number numbering style (`line-numbers-style[:<mode>]`):
    /// `"absolute"` (default), `"relative"`, or `"hybrid"`.
    pub fn line_numbers_style_for(&self, mode: Option<&str>) -> LineNumbersStyle {
        match self
            .str_per_mode(const { spec("line-numbers-style") }, mode)
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "relative" => LineNumbersStyle::Relative,
            "hybrid" => LineNumbersStyle::Hybrid,
            _ => LineNumbersStyle::Absolute,
        }
    }

    /// Whether the bracket at (or just before) point and its match are
    /// highlighted (Emacs `show-paren-mode`). Off by default for prose/data
    /// buffers (`markdown`, `toml`, `fundamental`, `text`) unless overridden.
    pub fn show_paren_for(&self, mode: Option<&str>) -> bool {
        const SHOW_PAREN: &OptionSpec = spec("show-paren");
        let default = spec_bool(SHOW_PAREN)
            && !matches!(
                mode,
                None | Some("markdown" | "toml" | "fundamental" | "text")
            );
        self.bool_per_mode(SHOW_PAREN, mode, default)
    }

    /// What clicking a buffer header's split icon does (`split-action[:<mode>]`).
    /// Defaults to `"term"` (a fresh terminal) for all panes unless overridden
    /// per mode or globally.
    ///
    /// Recognized values:
    /// - `"term"` (default, or any registered command name): split, focus the
    ///   new pane, and dispatch that command (e.g. `"term"`, `"find-file"`,
    ///   `"switch-buffer"`).
    /// - `"same"` / `"clone"`: split showing the same buffer
    /// - `"new"` / `"empty"`: split and open a new empty buffer
    /// - `"scratch"`: split and switch the new pane to `*scratch*`
    pub fn split_action_for(&self, mode: Option<&str>) -> String {
        self.str_per_mode(const { spec("split-action") }, mode)
            .to_string()
    }

    /// Where the buffer status/mode bar is displayed: `"top"` (default, inside
    /// each pane's top title bar) or `"bottom"` (classic Emacs-style status bar
    /// at the bottom of the frame). Always shown in exactly one position.
    pub fn mode_line_position(&self) -> ModeLinePosition {
        match self
            .str_of(const { spec("mode-line-position") })
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "bottom" => ModeLinePosition::Bottom,
            _ => ModeLinePosition::Top,
        }
    }

    /// Show each pane's top title header bar (`mode-line-position == "top"`).
    pub fn buffer_header(&self) -> bool {
        self.mode_line_position() == ModeLinePosition::Top
    }

    /// Show the classic bottom mode-line strip (`mode-line-position == "bottom"`).
    pub fn mode_line(&self) -> bool {
        self.mode_line_position() == ModeLinePosition::Bottom
    }

    /// How the in-window application menu is presented on Windows and Linux:
    /// `"compact"` (default, single hamburger button in the title bar) or
    /// `"classic"` (traditional horizontal menu bar below the title bar).
    pub fn menu_bar_style(&self) -> MenuBarStyle {
        match self
            .str_of(const { spec("menu-bar-style") })
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "classic" => MenuBarStyle::Classic,
            _ => MenuBarStyle::Compact,
        }
    }

    /// Which file tree opens for `Cmd+B` / `Cmd+Shift+E` (`"native"` default,
    /// or `"dired-sidebar"`).
    pub fn file_explorer_style(&self) -> FileExplorerStyle {
        match self
            .str_of(const { spec("file-explorer") })
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "dired-sidebar" | "dired" => FileExplorerStyle::DiredSidebar,
            _ => FileExplorerStyle::Native,
        }
    }

    /// Which edge of the workspace the native file explorer docks to
    /// (`"left"` default, or `"right"`).
    pub fn file_explorer_position(&self) -> FileExplorerPosition {
        match self
            .str_of(const { spec("file-explorer-position") })
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "right" => FileExplorerPosition::Right,
            _ => FileExplorerPosition::Left,
        }
    }

    /// Whether dotfiles (`.gitignore`, `.env`, …) are shown (dimmed) in the
    /// native file explorer (`file-explorer-show-hidden`, default `true`).
    pub fn file_explorer_show_hidden(&self) -> bool {
        self.bool_of(const { spec("file-explorer-show-hidden") })
    }

    /// How completion candidates are presented: `"popup"` (default) or `"minibuffer"`.
    pub fn completion_style(&self) -> CompletionStyle {
        match self.str_of(const { spec("completion-style") }) {
            "minibuffer" => CompletionStyle::Minibuffer,
            _ => CompletionStyle::Popup,
        }
    }

    /// Cursor shape: `"block"`, `"bar"`, or `"auto"`.
    pub fn cursor_style(&self) -> CursorStyle {
        match self.str_of(const { spec("cursor-style") }) {
            "block" => CursorStyle::Block,
            "bar" => CursorStyle::Bar,
            _ => CursorStyle::Auto,
        }
    }

    /// Cursor blink half-period in milliseconds (default 530).
    pub fn cursor_blink_interval(&self) -> u64 {
        self.f32_of(const { spec("cursor-blink-interval") }) as u64
    }

    /// Where backups go (`backup-directory` or `<persistence-dir>/backups`).
    pub fn backup_directory(&self) -> std::path::PathBuf {
        let dir = self.str_of(const { spec("backup-directory") });
        if dir.trim().is_empty() {
            crate::runtime::persistence_directory().join("backups")
        } else {
            std::path::PathBuf::from(crate::util::expand_tilde(dir.trim()))
        }
    }

    /// Loopback port for the MCP server (default 7811).
    pub fn mcp_server_port(&self) -> u16 {
        const PORT: &OptionSpec = spec("mcp-server-port");
        u16::try_from(self.usize_of(PORT)).unwrap_or(spec_usize(PORT) as u16)
    }

    /// A fixed bearer token for the MCP server; `None` generates a random one.
    pub fn mcp_server_token(&self) -> Option<&str> {
        Some(self.str_of(const { spec("mcp-server-token") }).trim()).filter(|t| !t.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BUNDLED_SYMBOL_FALLBACK_FONT, CompletionStyle, CursorStyle, KNOWN_OPTIONS, MenuBarStyle,
        ModeLinePosition, OptionValue, Settings, option_kind,
    };

    /// Every getter's default comes from `OPTIONS` with the type the getter
    /// expects (a mismatch would panic here), and the defaults are unchanged.
    #[test]
    fn getter_defaults() {
        let s = Settings::default();
        assert_eq!(s.font_family(), "Lilex");
        assert_eq!(s.font_size(), 15.0);
        assert_eq!(s.line_height(), 22.0);
        assert_eq!(s.tab_width(), 4);
        assert_eq!(s.tab_width_for(Some("rust")), 4);
        assert_eq!(s.completion_trigger_chars(None), ".");
        assert_eq!(s.indent_after(None), "");
        assert_eq!(s.align_after(None), "");
        assert!(s.electric_indent());
        assert!(s.show_paren_for(Some("rust")));
        assert_eq!(s.terminal_passthrough_keys(), "alt-x alt-:");
        assert!(s.terminal_shell_integration());
        assert_eq!(s.terminal_clipboard_policy(), "write-only");
        assert!(!s.terminal_prompt_gutter());
        assert_eq!(s.terminal_scrollback(), 10_000);
        assert_eq!(s.terminal_shell(), "");
        assert!(s.terminal_login_shell());
        assert_eq!(s.terminal_term(), "xterm-256color");
        assert_eq!(s.terminal_cursor_style(), "block");
        assert!(!s.terminal_bold_is_bright());
        assert!(KNOWN_OPTIONS.contains(&"show-welcome-screen"));
        assert!(s.show_welcome_screen());
        assert!(KNOWN_OPTIONS.contains(&"startup-buffer"));
        assert_eq!(s.startup_buffer(), "empty");
        assert!(KNOWN_OPTIONS.contains(&"new-buffer-menu"));
        assert!(s.new_buffer_menu_raw().is_none());
        assert!(KNOWN_OPTIONS.contains(&"restore-last-opened-files"));
        assert!(!s.restore_last_opened_files());
        assert_eq!(s.completion_style(), CompletionStyle::Popup);
        assert!(s.completion_auto());
        assert_eq!(s.completion_auto_prefix(), 1);
        assert_eq!(s.completion_max_rows(), 10);
        assert!(s.completion_show_detail());
        assert!(s.completion_show_kind());
        assert!(s.completion_capf());
        assert_eq!(s.helm_height(), 0.5);
        assert_eq!(s.cursor_style(), CursorStyle::Block);
        assert_eq!(s.cursor_width(), 2.0);
        assert!(s.cursor_blink());
        assert_eq!(s.cursor_blink_interval(), 530);
        assert!(s.line_numbers_for(None));
        assert!(!s.hl_line_for(None));
        assert!(s.scroll_bar());
        assert!(KNOWN_OPTIONS.contains(&"mode-line-position"));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
        assert!(KNOWN_OPTIONS.contains(&"menu-bar-style"));
        assert_eq!(s.menu_bar_style(), MenuBarStyle::Compact);
        assert!(!s.mode_line());
        assert!(s.buffer_header());
        assert!(!s.buffer_bevel());
        assert!(s.word_wrap_for(None));
        assert!(s.diagnostics_gutter());
        assert!(s.magit_gutter());
        assert_eq!(s.magit_gutter_width(), 2.0);
        assert!(KNOWN_OPTIONS.contains(&"magit-display-mode"));
        assert_eq!(s.magit_display_mode(), "split-right");
        assert!(s.magit_gutter_deleted());
        assert!(!s.lsp_log_on_start());
        assert!(s.auto_update());
        assert_eq!(s.divider_width(), 1.0);
        assert!(s.helm_fuzzy());
        assert!(!s.auto_revert());
        assert!(!s.mcp_server());
        assert_eq!(s.mcp_server_port(), 7811);
        assert_eq!(s.mcp_server_token(), None);
        assert_eq!(s.multiplexer_transport(), "tailscale");
        assert_eq!(s.multiplexer_hostname(), "");
        assert_eq!(
            s.multiplexer_control_url(),
            "https://controlplane.tailscale.com"
        );
        assert!(!s.multiplexer_ephemeral());
        assert_eq!(s.multiplexer_auth_policy(), "owner-only");
        assert_eq!(s.multiplexer_terminal_resize_policy(), "active");
        assert_eq!(s.multiplexer_local_https_port(), 7820);
        assert_eq!(s.multiplexer_exclude_patterns(), "");
        assert!(s.server());
        assert_eq!(s.helm_bevel_top(), 1.0);
        assert_eq!(s.helm_bevel_right(), 1.0);
        assert_eq!(s.helm_bevel_bottom(), 1.0);
        assert_eq!(s.helm_bevel_left(), 1.0);
    }

    #[test]
    fn style_options_parse_to_enums() {
        let mut s = Settings::default();
        s.set("cursor-style".into(), OptionValue::Str("auto".into()));
        assert_eq!(s.cursor_style(), CursorStyle::Auto);
        s.set("cursor-style".into(), OptionValue::Str("bogus".into()));
        assert_eq!(s.cursor_style(), CursorStyle::Auto);
        s.set(
            "completion-style".into(),
            OptionValue::Str("minibuffer".into()),
        );
        assert_eq!(s.completion_style(), CompletionStyle::Minibuffer);
        s.set("completion-style".into(), OptionValue::Str("bogus".into()));
        assert_eq!(s.completion_style(), CompletionStyle::Popup);
        s.set(
            "mode-line-position".into(),
            OptionValue::Str("bottom".into()),
        );
        assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
        assert!(s.mode_line());
        assert!(!s.buffer_header());
        s.set("mode-line-position".into(), OptionValue::Str("TOP".into()));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
        assert!(!s.mode_line());
        assert!(s.buffer_header());
        s.set(
            "mode-line-position".into(),
            OptionValue::Str("bogus".into()),
        );
        assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
        // Legacy boolean aliases always keep exactly one bar active.
        s.set("mode-line".into(), OptionValue::Bool(true));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
        assert!(s.mode_line() && !s.buffer_header());
        s.set("buffer-header".into(), OptionValue::Bool(true));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
        assert!(s.buffer_header() && !s.mode_line());
        s.set("buffer-header".into(), OptionValue::Bool(false));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
        assert!(s.mode_line() && !s.buffer_header());
        s.set("mode-line".into(), OptionValue::Bool(false));
        assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
        assert!(s.buffer_header() && !s.mode_line());
        s.set("menu-bar-style".into(), OptionValue::Str("classic".into()));
        assert_eq!(s.menu_bar_style(), MenuBarStyle::Classic);
        s.set("menu-bar-style".into(), OptionValue::Str("COMPACT".into()));
        assert_eq!(s.menu_bar_style(), MenuBarStyle::Compact);
        s.set("menu-bar-style".into(), OptionValue::Str("bogus".into()));
        assert_eq!(s.menu_bar_style(), MenuBarStyle::Compact);
    }

    /// Every advertised option must actually be a known Rust option — guards the
    /// `KNOWN_OPTIONS` list from drifting out of sync with `option_kind`.
    #[test]
    fn known_options_have_a_kind() {
        for key in KNOWN_OPTIONS {
            assert!(
                option_kind(key).is_some(),
                "{key} is in KNOWN_OPTIONS but has no option_kind arm"
            );
        }
        // No accidental duplicates.
        let mut seen = std::collections::HashSet::new();
        for key in KNOWN_OPTIONS {
            assert!(seen.insert(*key), "{key} listed twice in KNOWN_OPTIONS");
        }
    }

    #[test]
    fn show_paren_defaults_per_language_and_overrides() {
        let mut s = Settings::default();
        // On for code, off for prose/data buffers and plain text.
        assert!(s.show_paren_for(Some("rust")));
        assert!(s.show_paren_for(Some("python")));
        assert!(!s.show_paren_for(Some("markdown")));
        assert!(!s.show_paren_for(Some("toml")));
        assert!(!s.show_paren_for(Some("fundamental")));
        assert!(!s.show_paren_for(None));
        // A per-mode override wins over the per-language default…
        s.set("show-paren:markdown".into(), OptionValue::Bool(true));
        assert!(s.show_paren_for(Some("markdown")));
        // …and a global override applies where no per-mode value is set.
        s.set("show-paren".into(), OptionValue::Bool(false));
        assert!(!s.show_paren_for(Some("rust")));
        assert!(s.show_paren_for(Some("markdown"))); // per-mode still wins
    }

    #[test]
    fn coerces_native_and_string_values() {
        let mut s = Settings::default();
        // String form (back-compat) and native numbers both land as the float.
        s.set("font-size".into(), OptionValue::Str("13".into()));
        assert_eq!(s.font_size(), 13.0);
        s.set("font-size".into(), OptionValue::Int(16));
        assert_eq!(s.font_size(), 16.0);
        // Booleans from a native #t/#f and from a "true"/"false" string.
        s.set("completion-auto".into(), OptionValue::Bool(false));
        assert!(!s.completion_auto());
        s.set("completion-auto".into(), OptionValue::Str("true".into()));
        assert!(s.completion_auto());
        // String-typed option.
        s.set("cursor-style".into(), OptionValue::Str("bar".into()));
        assert_eq!(s.cursor_style(), CursorStyle::Bar);
    }

    #[test]
    fn rejects_degenerate_font_metrics() {
        let mut s = Settings::default();
        // Zero / negative sizes clamp to the floor instead of reaching the
        // renderer (a zero line height divides by zero there).
        s.set("line-height".into(), OptionValue::Float(0.0));
        assert_eq!(s.line_height(), 4.0);
        s.set("font-size".into(), OptionValue::Int(-3));
        assert_eq!(s.font_size(), 4.0);
        // Non-finite values are rejected; the previous value stays in force.
        s.set("line-height".into(), OptionValue::Float(20.0));
        s.set("line-height".into(), OptionValue::Float(f64::NAN));
        assert_eq!(s.line_height(), 20.0);
        s.set("font-size".into(), OptionValue::Str("inf".into()));
        assert_eq!(s.font_size(), 4.0);
    }

    #[test]
    fn clamps_at_write_time() {
        let mut s = Settings::default();
        s.set("helm-height".into(), OptionValue::Float(2.0)); // above the 0.95 max
        assert_eq!(s.helm_height(), 0.95);
        s.set("completion-max-rows".into(), OptionValue::Int(0)); // below the 1 min
        assert_eq!(s.completion_max_rows(), 1);
        s.set("terminal-scrollback".into(), OptionValue::Int(-10));
        assert_eq!(s.terminal_scrollback(), 0);
        s.set("terminal-scrollback".into(), OptionValue::Int(5_000_000));
        assert_eq!(s.terminal_scrollback(), 1_000_000);
    }

    #[test]
    fn title_bar_opacity_coerces_clamps_and_resets() {
        let mut s = Settings::default();
        assert!(KNOWN_OPTIONS.contains(&"title-bar-opacity"));
        assert_eq!(s.title_bar_opacity(), None);

        s.set("title-bar-opacity".into(), OptionValue::Float(0.85));
        assert_eq!(s.title_bar_opacity(), Some(0.85));

        s.set("title-bar-opacity".into(), OptionValue::Int(0));
        assert_eq!(s.title_bar_opacity(), Some(0.0));

        s.set("title-bar-opacity".into(), OptionValue::Int(1));
        assert_eq!(s.title_bar_opacity(), Some(1.0));

        s.set("title-bar-opacity".into(), OptionValue::Str("0.42".into()));
        assert!((s.title_bar_opacity().unwrap() - 0.42).abs() < 1e-6);

        // Out-of-bounds values clamp cleanly to 0.0..=1.0.
        s.set("title-bar-opacity".into(), OptionValue::Float(1.5));
        assert_eq!(s.title_bar_opacity(), Some(1.0));
        s.set("title-bar-opacity".into(), OptionValue::Float(-0.25));
        assert_eq!(s.title_bar_opacity(), Some(0.0));

        // Reset sentinels restore the platform/theme default (`None`).
        s.set("title-bar-opacity".into(), OptionValue::Bool(false));
        assert_eq!(s.title_bar_opacity(), None);

        s.set("title-bar-opacity".into(), OptionValue::Float(0.7));
        s.set("title-bar-opacity".into(), OptionValue::Str("auto".into()));
        assert_eq!(s.title_bar_opacity(), None);

        s.set("title-bar-opacity".into(), OptionValue::Float(0.7));
        s.set(
            "title-bar-opacity".into(),
            OptionValue::Symbol("default".into()),
        );
        assert_eq!(s.title_bar_opacity(), None);

        s.set("title-bar-opacity".into(), OptionValue::Float(0.7));
        s.set("title-bar-opacity".into(), OptionValue::Str("".into()));
        assert_eq!(s.title_bar_opacity(), None);
    }

    #[test]
    fn per_mode_override_and_uncoercible_is_ignored() {
        let mut s = Settings::default();
        // A `base:mode` value overrides only that mode; others keep the default.
        s.set(
            "line-numbers:dired-sidebar-mode".into(),
            OptionValue::Bool(false),
        );
        assert!(!s.line_numbers_for(Some("dired-sidebar-mode")));
        assert!(s.line_numbers_for(Some("rust")));
        // An un-coercible value leaves the previous value intact.
        s.set("font-size".into(), OptionValue::Int(16));
        s.set("font-size".into(), OptionValue::Str("abc".into()));
        assert_eq!(s.font_size(), 16.0);
    }

    #[test]
    fn completion_trigger_chars_per_language() {
        let mut s = Settings::default();
        // No config: `.` everywhere (added to server-advertised triggers).
        assert_eq!(s.completion_trigger_chars(Some("ocaml")), ".");
        // A per-language value applies only to that language.
        s.set(
            "completion-trigger-chars:ocaml".into(),
            OptionValue::Str(".".into()),
        );
        assert_eq!(s.completion_trigger_chars(Some("ocaml")), ".");
        assert_eq!(s.completion_trigger_chars(Some("rust")), ".");
        // A global value applies to languages without an override.
        s.set(
            "completion-trigger-chars".into(),
            OptionValue::Str(".:".into()),
        );
        assert_eq!(s.completion_trigger_chars(Some("rust")), ".:");
        assert_eq!(s.completion_trigger_chars(Some("ocaml")), "."); // override wins
    }

    #[test]
    fn tab_width_per_language_override() {
        let mut s = Settings::default();
        // No override: every language uses the global tab-width.
        assert_eq!(s.tab_width_for(Some("ocaml")), 4);
        assert_eq!(s.tab_width_for(None), 4);
        // A `tab-width:<lang>` override applies only to that language. `set`
        // coerces it to the base's Int type…
        s.set("tab-width:ocaml".into(), OptionValue::Int(2));
        assert_eq!(s.tab_width_for(Some("ocaml")), 2);
        assert_eq!(s.tab_width_for(Some("rust")), 4); // untouched
        // …including the string form `(set-option "tab-width:ruby" "2")`.
        s.set("tab-width:ruby".into(), OptionValue::Str("2".into()));
        assert_eq!(s.tab_width_for(Some("ruby")), 2);
        // A changed global tab-width flows to languages without an override.
        s.set("tab-width".into(), OptionValue::Int(8));
        assert_eq!(s.tab_width_for(Some("go")), 8);
        assert_eq!(s.tab_width_for(Some("ocaml")), 2); // override still wins
    }

    #[test]
    fn split_action_defaults_to_term_and_allows_overrides() {
        let mut s = Settings::default();
        assert_eq!(s.split_action_for(None), "term");
        assert_eq!(s.split_action_for(Some("rust-mode")), "term");
        assert_eq!(s.split_action_for(Some("term")), "term");

        // Global override applies when no per-mode override is set.
        s.set("split-action".into(), OptionValue::Str("same".into()));
        assert_eq!(s.split_action_for(None), "same");
        assert_eq!(s.split_action_for(Some("rust-mode")), "same");
        assert_eq!(s.split_action_for(Some("term")), "same");

        // Per-mode override wins over the global value.
        s.set("split-action:term".into(), OptionValue::Str("term".into()));
        assert_eq!(s.split_action_for(Some("term")), "term");
        s.set("split-action:term".into(), OptionValue::Str("same".into()));
        assert_eq!(s.split_action_for(Some("term")), "same");
        s.set(
            "split-action:rust-mode".into(),
            OptionValue::Str("find-file".into()),
        );
        assert_eq!(s.split_action_for(Some("rust-mode")), "find-file");
    }

    #[test]
    fn editing_typography_and_lsp_options() {
        use super::LineNumbersStyle;
        let mut s = Settings::default();

        // Defaults.
        assert!(!s.indent_tabs_mode_for(None));
        assert_eq!(s.line_numbers_style_for(None), LineNumbersStyle::Absolute);
        assert_eq!(s.scroll_margin(), 0);
        assert_eq!(s.hscroll_margin(), 1);
        assert_eq!(s.fill_column_for(None), 80);
        assert!(!s.fill_column_indicator_for(None));
        assert!(!s.require_final_newline_for(None));
        assert!(!s.delete_trailing_whitespace_on_save_for(None));
        assert!(!s.completion_case_insensitive());
        assert!(!s.completion_fuzzy());
        assert_eq!(s.lsp_live_debounce_ms(), 300);
        assert_eq!(s.terminal_font_family(), "");
        assert_eq!(s.effective_terminal_font_size(14.0), 14.0);
        assert_eq!(s.effective_terminal_line_height(21.0), 21.0);

        // Per-mode overrides.
        s.set("indent-tabs-mode:go".into(), OptionValue::Bool(true));
        assert!(s.indent_tabs_mode_for(Some("go")));
        assert!(!s.indent_tabs_mode_for(Some("rust")));

        s.set(
            "line-numbers-style".into(),
            OptionValue::Str("hybrid".into()),
        );
        s.set(
            "line-numbers-style:org-mode".into(),
            OptionValue::Str("relative".into()),
        );
        assert_eq!(s.line_numbers_style_for(None), LineNumbersStyle::Hybrid);
        assert_eq!(
            s.line_numbers_style_for(Some("org-mode")),
            LineNumbersStyle::Relative
        );

        s.set("fill-column:rust".into(), OptionValue::Int(100));
        s.set("fill-column-indicator:rust".into(), OptionValue::Bool(true));
        assert_eq!(s.fill_column_for(Some("rust")), 100);
        assert_eq!(s.fill_column_for(Some("go")), 80);
        assert!(s.fill_column_indicator_for(Some("rust")));
        assert!(!s.fill_column_indicator_for(Some("go")));

        s.set("require-final-newline".into(), OptionValue::Bool(true));
        s.set(
            "require-final-newline:markdown".into(),
            OptionValue::Bool(false),
        );
        assert!(s.require_final_newline_for(Some("rust")));
        assert!(!s.require_final_newline_for(Some("markdown")));

        s.set(
            "delete-trailing-whitespace-on-save:rust".into(),
            OptionValue::Bool(true),
        );
        assert!(s.delete_trailing_whitespace_on_save_for(Some("rust")));
        assert!(!s.delete_trailing_whitespace_on_save_for(Some("markdown")));

        // Clamping.
        s.set("scroll-margin".into(), OptionValue::Int(200));
        assert_eq!(s.scroll_margin(), 50);
        s.set("hscroll-margin".into(), OptionValue::Int(-5));
        assert_eq!(s.hscroll_margin(), 0);
        s.set("lsp-live-debounce-ms".into(), OptionValue::Int(50_000));
        assert_eq!(s.lsp_live_debounce_ms(), 10_000);

        // Default fallbacks put the bundled Nerd Font symbols ahead of platform
        // symbol fonts so PUA icons never collide with system symbol glyphs.
        let default_fbs = s.font_fallback_families();
        assert_eq!(default_fbs[0], BUNDLED_SYMBOL_FALLBACK_FONT);
        assert!(default_fbs.len() > 1);

        // User-configured fallbacks prepend ahead of bundled + platform defaults.
        s.set(
            "font-fallbacks".into(),
            OptionValue::Str("PingFang SC, Menlo".into()),
        );
        let custom_fbs = s.font_fallback_families();
        assert_eq!(custom_fbs[0], "PingFang SC");
        assert_eq!(custom_fbs[1], "Menlo");
        assert_eq!(custom_fbs[2], BUNDLED_SYMBOL_FALLBACK_FONT);

        // Font fallbacks deduplicate repeated user, bundled, and platform families.
        s.set(
            "font-fallbacks".into(),
            OptionValue::Str("Symbols Nerd Font Mono, , Menlo, PingFang SC".into()),
        );
        let fbs = s.font_fallback_families();
        assert_eq!(fbs[0], "Symbols Nerd Font Mono");
        assert_eq!(fbs[1], "Menlo");
        assert_eq!(fbs[2], "PingFang SC");
        assert_eq!(
            fbs.iter()
                .filter(|f| f.as_str() == BUNDLED_SYMBOL_FALLBACK_FONT)
                .count(),
            1
        );
        assert_eq!(fbs.iter().filter(|f| f.as_str() == "Menlo").count(), 1);

        // Independent terminal typography overrides editor defaults when set.
        s.set(
            "terminal-font-family".into(),
            OptionValue::Str("JetBrainsMono Nerd Font".into()),
        );
        s.set("terminal-font-size".into(), OptionValue::Float(12.0));
        s.set("terminal-line-height".into(), OptionValue::Float(16.0));
        assert_eq!(s.terminal_font().family.as_ref(), "JetBrainsMono Nerd Font");
        assert_eq!(s.effective_terminal_font_size(14.0), 12.0);
        assert_eq!(s.effective_terminal_line_height(21.0), 16.0);
        // Sub-4px terminal size falls back to editor size.
        s.set("terminal-font-size".into(), OptionValue::Float(2.0));
        assert_eq!(s.effective_terminal_font_size(14.0), 14.0);
    }

    #[test]
    fn string_options_strip_trailing_line_breaks() {
        let mut s = Settings::default();
        s.set(
            "macros-analytics-zone-id".into(),
            OptionValue::Str("zone-123\r\n".into()),
        );
        assert!(matches!(
            s.get_raw("macros-analytics-zone-id"),
            Some(OptionValue::Str(v)) if v == "zone-123"
        ));

        s.set("font-family".into(), OptionValue::Str("Lilex\n".into()));
        assert_eq!(s.font().family.as_ref(), "Lilex");

        s.set(
            "custom-spaces".into(),
            OptionValue::Str(" keep \u{2028}".into()),
        );
        assert!(matches!(
            s.get_raw("custom-spaces"),
            Some(OptionValue::Str(v)) if v == " keep "
        ));
    }

    #[test]
    fn file_explorer_options_defaults_and_parsing() {
        let mut s = Settings::default();
        assert_eq!(s.file_explorer_style(), super::FileExplorerStyle::Native);
        assert_eq!(
            s.file_explorer_position(),
            super::FileExplorerPosition::Left
        );
        assert!(s.file_explorer_show_hidden());

        s.set(
            "file-explorer".into(),
            OptionValue::Str("dired-sidebar".into()),
        );
        s.set(
            "file-explorer-position".into(),
            OptionValue::Str("right".into()),
        );
        s.set("file-explorer-show-hidden".into(), OptionValue::Bool(false));

        assert_eq!(
            s.file_explorer_style(),
            super::FileExplorerStyle::DiredSidebar
        );
        assert_eq!(
            s.file_explorer_position(),
            super::FileExplorerPosition::Right
        );
        assert!(!s.file_explorer_show_hidden());
    }
}
