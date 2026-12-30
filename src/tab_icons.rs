//! Solid-background squircle tab icons for title-bar tabs, the workspace buffer
//! switcher, and per-buffer title headers.
//!
//! Built-in [`TabIcon`] variants resolve to full-color 256×256 squircle PNGs
//! bundled under `assets/icons/tabs/` and rendered via `gpui::img`. Theme-adaptive
//! icons (such as [`TabIcon::Macros`]) automatically switch between their dark
//! and light variants to match the active [`Theme`].
//!
//! Plugins and user configs can also register custom raster icons (PNG, WebP,
//! JPEG, GIF) via `plugin.json` or `(define-icon …)` in Scheme. Custom icons
//! are decoded and normalized into 256×256 premultiplied squircles on
//! registration, addressed by cheap `Copy` [`CustomIconId`] handles, and work
//! identically across single-icon headers, receding multi-pane tab stacks,
//! switcher rows, and `new-buffer-menu`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use gpui::{
    AnyElement, App, AssetSource, ImageSource, IntoElement, ObjectFit, RenderImage, Styled,
    StyledImage, Window, px,
};
use serde::{Deserialize, Serialize};

use crate::terminal_name::{AiAgent, detect_agent_from_buffer_name};
use crate::theme::Theme;

/// Maximum on-disk byte size accepted for a custom plugin icon (4 MiB).
const MAX_CUSTOM_ICON_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum width or height accepted for a custom plugin icon before downscaling.
const MAX_CUSTOM_ICON_DIM: u32 = 4096;

/// Cheap `Copy` handle identifying a plugin- or user-registered custom icon in
/// the process-wide registry. `rev` increments whenever the same icon name is
/// re-registered (e.g. on live plugin reload) so GPU render caches refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CustomIconId {
    pub id: u32,
    pub rev: u32,
}

/// Optional title-bar tab visibility tier declared by a plugin for its custom
/// buffers or modes (`"primary"`, `"companion"`, or `"internal"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginTabTier {
    /// Shown directly as a standalone tab in the active tab group and switcher.
    Primary,
    /// Workspace companion / auxiliary pane (deprioritized behind `Primary`).
    Companion,
    /// Internal / system buffer hidden from standalone tabs and placed under
    /// the collapsible "Special" switcher section.
    Internal,
}

impl PluginTabTier {
    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        let norm = lower.trim_start_matches(':');
        match norm {
            "primary" => Some(Self::Primary),
            "companion" | "auxiliary" => Some(Self::Companion),
            "internal" | "special" | "hidden" => Some(Self::Internal),
            _ => None,
        }
    }
}

/// Registration specification for a custom plugin/user tab icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomIconSpec {
    /// Icon name (case-insensitive, e.g. `"k8s"`, `"email"`).
    pub name: String,
    /// Primary (and dark-theme) raster image path (PNG, WebP, JPEG, GIF).
    pub path: PathBuf,
    /// Optional light-theme image variant path.
    pub light_path: Option<PathBuf>,
    /// Whether to apply the native 256×256 superellipse squircle mask on load.
    pub squircle: bool,
    /// Major or special mode names that automatically resolve to this icon.
    pub modes: Vec<String>,
    /// Buffer names or `*prefix-*` patterns that automatically resolve to this icon.
    pub buffers: Vec<String>,
    /// Case-insensitive buffer name prefixes that automatically resolve to this icon.
    pub buffer_prefixes: Vec<String>,
    /// File extensions (with or without leading `.`) that resolve to this icon.
    pub extensions: Vec<String>,
    /// Optional tab visibility tier applied to buffers matching this icon's
    /// modes or buffer rules.
    pub tier: Option<PluginTabTier>,
}

/// Visual polarity of the active theme, used to select dark or light variants
/// of theme-adaptive tab icons (such as [`TabIcon::Macros`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconAppearance {
    Dark,
    Light,
}

impl IconAppearance {
    /// Resolve the icon appearance from a [`Theme`].
    pub fn from_theme(theme: &Theme) -> Self {
        if crate::glass::is_dark(theme.title_bar_bg()) {
            Self::Dark
        } else {
            Self::Light
        }
    }

    /// Resolve the active icon appearance from the live [`Theme`] global,
    /// falling back to the window's OS appearance before the theme loads.
    pub fn from_context(window: &Window, cx: &App) -> Self {
        cx.try_global::<Theme>().map_or_else(
            || {
                if crate::gui_settings::is_dark_appearance(window.appearance()) {
                    Self::Dark
                } else {
                    Self::Light
                }
            },
            Self::from_theme,
        )
    }
}

/// Visual icon displayed to the left of a tab label and on the left side of
/// each buffer's title header bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabIcon {
    // Real AI coding agent brand icons.
    Antigravity,
    Claude,
    Cursor,
    Codex,
    Gemini,
    Copilot,
    Aider,
    OpenCode,

    // Common buffer, language, and tool tab types.
    Terminal,
    Macros,
    Rust,
    Python,
    TypeScript,
    JavaScript,
    Scheme,
    C,
    Cpp,
    Go,
    Zig,
    Java,
    Ruby,
    Lua,
    Swift,
    CSharp,
    Kotlin,
    Php,
    Nix,
    Elixir,
    Haskell,
    OCaml,
    R,
    Scala,
    Shell,
    Docker,
    Html,
    Css,
    Json,
    Yaml,
    Toml,
    Config,
    Sql,
    Markdown,
    Org,
    Prose,
    Grid,
    Hex,
    Git,
    Folder,
    Search,
    Web,
    Help,
    Debug,
    Image,
    Code,
    Text,
    File,

    /// Plugin- or user-registered custom icon backed by the runtime icon registry.
    Custom(CustomIconId),
}

impl TabIcon {
    /// Every bundled tab icon variant (used by tests to verify asset coverage
    /// and SVG rasterization).
    #[cfg(test)]
    pub const ALL: &'static [Self] = &[
        Self::Antigravity,
        Self::Claude,
        Self::Cursor,
        Self::Codex,
        Self::Gemini,
        Self::Copilot,
        Self::Aider,
        Self::OpenCode,
        Self::Terminal,
        Self::Macros,
        Self::Rust,
        Self::Python,
        Self::TypeScript,
        Self::JavaScript,
        Self::Scheme,
        Self::C,
        Self::Cpp,
        Self::Go,
        Self::Zig,
        Self::Java,
        Self::Ruby,
        Self::Lua,
        Self::Swift,
        Self::CSharp,
        Self::Kotlin,
        Self::Php,
        Self::Nix,
        Self::Elixir,
        Self::Haskell,
        Self::OCaml,
        Self::R,
        Self::Scala,
        Self::Shell,
        Self::Docker,
        Self::Html,
        Self::Css,
        Self::Json,
        Self::Yaml,
        Self::Toml,
        Self::Config,
        Self::Sql,
        Self::Markdown,
        Self::Org,
        Self::Prose,
        Self::Grid,
        Self::Hex,
        Self::Git,
        Self::Folder,
        Self::Search,
        Self::Web,
        Self::Help,
        Self::Debug,
        Self::Image,
        Self::Code,
        Self::Text,
        Self::File,
    ];

    /// Embedded asset path inside `assets/` for GPUI's `AssetRegistry`, or
    /// `None` for runtime-registered custom plugin icons.
    pub const fn asset_path(self) -> Option<&'static str> {
        match self {
            Self::Antigravity => Some("icons/tabs/antigravity.png"),
            Self::Claude => Some("icons/tabs/claude.png"),
            Self::Cursor => Some("icons/tabs/cursor.png"),
            Self::Codex => Some("icons/tabs/codex.png"),
            Self::Gemini => Some("icons/tabs/gemini.png"),
            Self::Copilot => Some("icons/tabs/copilot.png"),
            Self::Aider => Some("icons/tabs/aider.png"),
            Self::OpenCode => Some("icons/tabs/opencode.png"),
            Self::Terminal => Some("icons/tabs/terminal.png"),
            Self::Macros => Some("icons/tabs/macros.png"),
            Self::Rust => Some("icons/tabs/rust.png"),
            Self::Python => Some("icons/tabs/python.png"),
            Self::TypeScript => Some("icons/tabs/typescript.png"),
            Self::JavaScript => Some("icons/tabs/javascript.png"),
            Self::Scheme => Some("icons/tabs/scheme.png"),
            Self::C => Some("icons/tabs/c.png"),
            Self::Cpp => Some("icons/tabs/cpp.png"),
            Self::Go => Some("icons/tabs/go.png"),
            Self::Zig => Some("icons/tabs/zig.png"),
            Self::Java => Some("icons/tabs/java.png"),
            Self::Ruby => Some("icons/tabs/ruby.png"),
            Self::Lua => Some("icons/tabs/lua.png"),
            Self::Swift => Some("icons/tabs/swift.png"),
            Self::CSharp => Some("icons/tabs/csharp.png"),
            Self::Kotlin => Some("icons/tabs/kotlin.png"),
            Self::Php => Some("icons/tabs/php.png"),
            Self::Nix => Some("icons/tabs/nix.png"),
            Self::Elixir => Some("icons/tabs/elixir.png"),
            Self::Haskell => Some("icons/tabs/haskell.png"),
            Self::OCaml => Some("icons/tabs/ocaml.png"),
            Self::R => Some("icons/tabs/r.png"),
            Self::Scala => Some("icons/tabs/scala.png"),
            Self::Shell => Some("icons/tabs/shell.png"),
            Self::Docker => Some("icons/tabs/docker.png"),
            Self::Html => Some("icons/tabs/html.png"),
            Self::Css => Some("icons/tabs/css.png"),
            Self::Json => Some("icons/tabs/json.png"),
            Self::Yaml => Some("icons/tabs/yaml.png"),
            Self::Toml => Some("icons/tabs/toml.png"),
            Self::Config => Some("icons/tabs/config.png"),
            Self::Sql => Some("icons/tabs/sql.png"),
            Self::Markdown => Some("icons/tabs/markdown.png"),
            Self::Org => Some("icons/tabs/org.png"),
            Self::Prose => Some("icons/tabs/prose.png"),
            Self::Grid => Some("icons/tabs/grid.png"),
            Self::Hex => Some("icons/tabs/hex.png"),
            Self::Git => Some("icons/tabs/git.png"),
            Self::Folder => Some("icons/tabs/folder.png"),
            Self::Search => Some("icons/tabs/search.png"),
            Self::Web => Some("icons/tabs/web.png"),
            Self::Help => Some("icons/tabs/help.png"),
            Self::Debug => Some("icons/tabs/debug.png"),
            Self::Image => Some("icons/tabs/image.png"),
            Self::Code => Some("icons/tabs/code.png"),
            Self::Text => Some("icons/tabs/text.png"),
            Self::File => Some("icons/tabs/file.png"),
            Self::Custom(_) => None,
        }
    }

    /// Embedded asset path inside `assets/` for GPUI's `AssetRegistry`,
    /// choosing a light-mode variant when one exists for this icon.
    pub const fn asset_path_for(self, appearance: IconAppearance) -> Option<&'static str> {
        match (self, appearance) {
            (Self::Macros, IconAppearance::Light) => Some("icons/tabs/macros-light.png"),
            _ => self.asset_path(),
        }
    }

    const fn cache_key(self, appearance: IconAppearance) -> Option<IconCacheKey> {
        match self {
            Self::Custom(cid) => Some(IconCacheKey::Custom(cid, appearance)),
            _ => match self.asset_path_for(appearance) {
                Some(path) => Some(IconCacheKey::Builtin(path)),
                None => None,
            },
        }
    }

    /// Map a recognized terminal AI coding agent to its brand squircle icon.
    pub const fn from_agent(agent: AiAgent) -> Self {
        match agent {
            AiAgent::Antigravity => Self::Antigravity,
            AiAgent::Claude => Self::Claude,
            AiAgent::Cursor => Self::Cursor,
            AiAgent::Codex => Self::Codex,
            AiAgent::Gemini => Self::Gemini,
            AiAgent::Copilot => Self::Copilot,
            AiAgent::Aider => Self::Aider,
            AiAgent::OpenCode => Self::OpenCode,
        }
    }

    /// Resolve an icon by name (case-insensitive, used by Scheme-configurable
    /// menus such as `new-buffer-menu`, `(set-buffer-icon …)`, and plugin
    /// manifests). Checks custom registered plugin icons first, then every
    /// built-in [`TabIcon`] variant name and common buffer/mode alias.
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        let norm = lower.trim_start_matches(':');
        if norm.is_empty() {
            return None;
        }
        if let Some(custom) = lookup_custom_icon_by_name(norm) {
            return Some(custom);
        }
        Self::builtin_from_name(norm)
    }

    /// Canonical names of all built-in tab icons (in declaration order).
    pub const BUILTIN_NAMES: &'static [&'static str] = &[
        "antigravity",
        "claude",
        "cursor",
        "codex",
        "gemini",
        "copilot",
        "aider",
        "opencode",
        "terminal",
        "macros",
        "rust",
        "python",
        "typescript",
        "javascript",
        "scheme",
        "c",
        "cpp",
        "go",
        "zig",
        "java",
        "ruby",
        "lua",
        "swift",
        "csharp",
        "kotlin",
        "php",
        "nix",
        "elixir",
        "haskell",
        "ocaml",
        "r",
        "scala",
        "shell",
        "docker",
        "html",
        "css",
        "json",
        "yaml",
        "toml",
        "config",
        "sql",
        "markdown",
        "org",
        "prose",
        "grid",
        "hex",
        "git",
        "folder",
        "search",
        "web",
        "help",
        "debug",
        "image",
        "code",
        "text",
        "file",
    ];

    fn builtin_from_name(norm: &str) -> Option<Self> {
        match norm {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "cursor" | "cursor-agent" => Some(Self::Cursor),
            "codex" => Some(Self::Codex),
            "gemini" => Some(Self::Gemini),
            "copilot" => Some(Self::Copilot),
            "aider" => Some(Self::Aider),
            "opencode" => Some(Self::OpenCode),
            "terminal" | "term" | "eshell" => Some(Self::Terminal),
            "macros" | "scratch" | "welcome" | "anvil" | "ibuffer" | "multiplexer" => {
                Some(Self::Macros)
            }
            "rust" | "rs" => Some(Self::Rust),
            "python" | "py" => Some(Self::Python),
            "typescript" | "ts" | "tsx" => Some(Self::TypeScript),
            "javascript" | "js" | "jsx" => Some(Self::JavaScript),
            "scheme" | "steel" | "scm" | "lisp" => Some(Self::Scheme),
            "c" => Some(Self::C),
            "cpp" | "c++" => Some(Self::Cpp),
            "go" | "golang" => Some(Self::Go),
            "zig" => Some(Self::Zig),
            "java" => Some(Self::Java),
            "ruby" | "rb" => Some(Self::Ruby),
            "lua" => Some(Self::Lua),
            "swift" => Some(Self::Swift),
            "csharp" | "c#" | "cs" => Some(Self::CSharp),
            "kotlin" | "kt" => Some(Self::Kotlin),
            "php" => Some(Self::Php),
            "nix" => Some(Self::Nix),
            "elixir" | "ex" | "exs" => Some(Self::Elixir),
            "haskell" | "hs" => Some(Self::Haskell),
            "ocaml" | "ml" => Some(Self::OCaml),
            "r" => Some(Self::R),
            "scala" | "sbt" => Some(Self::Scala),
            "shell" | "bash" | "sh" | "zsh" | "fish" | "powershell" | "ps1" => Some(Self::Shell),
            "docker" | "dockerfile" | "container" => Some(Self::Docker),
            "html" | "xml" => Some(Self::Html),
            "css" | "scss" => Some(Self::Css),
            "json" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            "toml" => Some(Self::Toml),
            "config" => Some(Self::Config),
            "sql" => Some(Self::Sql),
            "markdown" | "md" => Some(Self::Markdown),
            "org" | "org-agenda" => Some(Self::Org),
            "prose" | "writer" => Some(Self::Prose),
            "grid" | "spreadsheet" | "sheet" | "csv" | "xlsx" => Some(Self::Grid),
            "hex" | "hexl" | "binary" => Some(Self::Hex),
            "git" | "magit" | "diff" | "ediff" => Some(Self::Git),
            "folder" | "dired" | "dir" | "directory" => Some(Self::Folder),
            "search" | "grep" | "occur" => Some(Self::Search),
            "web" | "browser" | "skim" | "feeds" => Some(Self::Web),
            "help" | "docs" | "doc" => Some(Self::Help),
            "debug" | "dap" | "compile" => Some(Self::Debug),
            "image" | "plot" | "chart" => Some(Self::Image),
            "code" => Some(Self::Code),
            "text" | "txt" => Some(Self::Text),
            "file" | "buffer" | "empty" => Some(Self::File),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum IconCacheKey {
    Builtin(&'static str),
    Custom(CustomIconId, IconAppearance),
}

type ScaledIconCache = HashMap<(IconCacheKey, u32), Arc<RenderImage>>;
type StackedIconCache = HashMap<([Option<IconCacheKey>; 2], u32), Arc<RenderImage>>;

static SCALED_ICON_CACHE: OnceLock<Mutex<ScaledIconCache>> = OnceLock::new();
static STACKED_ICON_CACHE: OnceLock<Mutex<StackedIconCache>> = OnceLock::new();

fn scaled_icon_cache() -> &'static Mutex<ScaledIconCache> {
    SCALED_ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stacked_icon_cache() -> &'static Mutex<StackedIconCache> {
    STACKED_ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn evict_custom_icon_from_caches(id: u32) {
    if let Ok(mut guard) = scaled_icon_cache().lock() {
        guard.retain(|(key, _), _| !matches!(key, IconCacheKey::Custom(cid, _) if cid.id == id));
    }
    if let Ok(mut guard) = stacked_icon_cache().lock() {
        guard.retain(|(keys, _), _| {
            !keys
                .iter()
                .flatten()
                .any(|key| matches!(key, IconCacheKey::Custom(cid, _) if cid.id == id))
        });
    }
}

#[derive(Clone, Debug)]
enum BufferNameRule {
    /// Exact match against normalized lowercased buffer name (e.g. `"*k8s*"`).
    Exact(String),
    /// Prefix + trailing `*` match for patterns like `"*k8s-*"`, `"*k8s:*"`, `"*k8s *"`.
    StarPrefix(String),
}

impl BufferNameRule {
    fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        // Treat `*foo-*`, `*foo:*`, `*foo *` as matching any `*foo-...*` buffer.
        if let Some(stem) = lower.strip_suffix('*')
            && stem.starts_with('*')
            && stem.len() > 2
            && matches!(stem.as_bytes().last(), Some(b'-' | b':' | b' ' | b'/'))
        {
            return Some(Self::StarPrefix(stem.to_string()));
        }
        Some(Self::Exact(lower))
    }

    fn matches(&self, bare_lower: &str) -> bool {
        match self {
            Self::Exact(exact) => bare_lower == exact,
            Self::StarPrefix(prefix) => bare_lower.starts_with(prefix) && bare_lower.ends_with('*'),
        }
    }
}

#[derive(Clone)]
struct CustomIconEntry {
    handle: CustomIconId,
    name: String,
    dark: Arc<image::RgbaImage>,
    light: Option<Arc<image::RgbaImage>>,
    modes: Vec<String>,
    buffers: Vec<BufferNameRule>,
    buffer_prefixes: Vec<String>,
    extensions: Vec<String>,
    tier: Option<PluginTabTier>,
}

#[derive(Default)]
struct CustomIconRegistry {
    next_id: u32,
    by_name: HashMap<String, u32>,
    entries: HashMap<u32, CustomIconEntry>,
    /// Registration order (newest last), so later registrations take precedence.
    order: Vec<u32>,
    /// Explicit mode-to-tab-tier overrides registered via `(define-mode-tab-tier …)`.
    mode_tiers: HashMap<String, PluginTabTier>,
}

static CUSTOM_ICON_REGISTRY: OnceLock<RwLock<CustomIconRegistry>> = OnceLock::new();

fn custom_registry() -> &'static RwLock<CustomIconRegistry> {
    CUSTOM_ICON_REGISTRY.get_or_init(|| RwLock::new(CustomIconRegistry::default()))
}

fn normalize_icon_name(raw: &str) -> String {
    raw.trim().trim_start_matches(':').to_ascii_lowercase()
}

fn normalize_mode_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_suffix("-mode").unwrap_or(&lower).to_string()
}

fn normalize_extension(raw: &str) -> String {
    raw.trim().trim_start_matches('.').to_ascii_lowercase()
}

/// Decode a custom raster image from disk into a 256×256 premultiplied RGBA8
/// bitmap, optionally clipping it to the native Macros superellipse squircle.
fn decode_custom_icon_image(path: &Path, squircle: bool) -> Result<Arc<image::RgbaImage>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot read icon '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("icon path is not a file: '{}'", path.display()));
    }
    if meta.len() > MAX_CUSTOM_ICON_BYTES {
        return Err(format!(
            "icon '{}' exceeds maximum size of {} MiB",
            path.display(),
            MAX_CUSTOM_ICON_BYTES / (1024 * 1024)
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed reading icon '{}': {e}", path.display()))?;
    decode_custom_icon_bytes(&bytes, squircle)
        .map_err(|e| format!("failed decoding icon '{}': {e}", path.display()))
}

/// Decode raster image bytes (PNG/WebP/JPEG/GIF) into a 256×256 premultiplied
/// RGBA8 bitmap, preserving aspect ratio for non-square inputs and optionally
/// applying the native Macros superellipse squircle alpha mask.
fn decode_custom_icon_bytes(bytes: &[u8], squircle: bool) -> Result<Arc<image::RgbaImage>, String> {
    let decoded = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let (w, h) = (decoded.width(), decoded.height());
    if w == 0 || h == 0 {
        return Err("image has zero dimensions".to_string());
    }
    if w > MAX_CUSTOM_ICON_DIM || h > MAX_CUSTOM_ICON_DIM {
        return Err(format!(
            "image dimensions {w}x{h} exceed maximum {MAX_CUSTOM_ICON_DIM}x{MAX_CUSTOM_ICON_DIM}"
        ));
    }

    let mut rgba = decoded.into_rgba8();
    // Premultiply alpha before resizing to avoid dark halos around transparent edges.
    for p in rgba.pixels_mut() {
        let a = p[3] as u32;
        p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
        p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
        p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
    }

    let mut canvas = if w == ICON_SRC_DIM && h == ICON_SRC_DIM {
        rgba
    } else if w == h {
        image::imageops::resize(
            &rgba,
            ICON_SRC_DIM,
            ICON_SRC_DIM,
            image::imageops::FilterType::CatmullRom,
        )
    } else {
        // Fit inside 256×256 preserving aspect ratio, centered on transparent canvas.
        let scale = (ICON_SRC_DIM as f32) / (w.max(h) as f32);
        let new_w = ((w as f32 * scale).round() as u32).clamp(1, ICON_SRC_DIM);
        let new_h = ((h as f32 * scale).round() as u32).clamp(1, ICON_SRC_DIM);
        let resized =
            image::imageops::resize(&rgba, new_w, new_h, image::imageops::FilterType::CatmullRom);
        let mut bg = image::RgbaImage::new(ICON_SRC_DIM, ICON_SRC_DIM);
        let ox = (ICON_SRC_DIM - new_w) / 2;
        let oy = (ICON_SRC_DIM - new_h) / 2;
        for y in 0..new_h {
            for x in 0..new_w {
                bg.put_pixel(ox + x, oy + y, *resized.get_pixel(x, y));
            }
        }
        bg
    };

    if squircle {
        for y in 0..ICON_SRC_DIM {
            let py = y as f32 + 0.5;
            for x in 0..ICON_SRC_DIM {
                let px = x as f32 + 0.5;
                let sd = squircle_sdf(px, py);
                if sd >= 0.5 {
                    continue;
                }
                let p = canvas.get_pixel_mut(x, y);
                if sd <= -0.5 {
                    *p = image::Rgba([0, 0, 0, 0]);
                } else {
                    let cov = (sd + 0.5).clamp(0.0, 1.0);
                    p[0] = (p[0] as f32 * cov).round().clamp(0.0, 255.0) as u8;
                    p[1] = (p[1] as f32 * cov).round().clamp(0.0, 255.0) as u8;
                    p[2] = (p[2] as f32 * cov).round().clamp(0.0, 255.0) as u8;
                    p[3] = (p[3] as f32 * cov).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    Ok(Arc::new(canvas))
}

/// Register (or update) a custom plugin/user icon in the process-wide registry.
///
/// Decodes and validates the image(s) immediately so GPUI paint closures never
/// touch the filesystem. Re-registering an existing name updates its image and
/// rules in place, bumping its revision and evicting stale scaled/stacked cache
/// entries.
pub fn register_custom_icon(spec: CustomIconSpec) -> Result<TabIcon, String> {
    let name = normalize_icon_name(&spec.name);
    if name.is_empty() {
        return Err("icon name cannot be empty".to_string());
    }
    let dark = decode_custom_icon_image(&spec.path, spec.squircle)?;
    let light = match &spec.light_path {
        Some(lp) => Some(decode_custom_icon_image(lp, spec.squircle)?),
        None => None,
    };

    let modes: Vec<String> = spec
        .modes
        .iter()
        .map(|m| normalize_mode_name(m))
        .filter(|m| !m.is_empty())
        .collect();
    let buffers: Vec<BufferNameRule> = spec
        .buffers
        .iter()
        .filter_map(|b| BufferNameRule::parse(b))
        .collect();
    let buffer_prefixes: Vec<String> = spec
        .buffer_prefixes
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let extensions: Vec<String> = spec
        .extensions
        .iter()
        .map(|e| normalize_extension(e))
        .filter(|e| !e.is_empty())
        .collect();

    let mut reg = custom_registry()
        .write()
        .map_err(|_| "icon registry lock poisoned".to_string())?;
    let (id, rev) = if let Some(&existing_id) = reg.by_name.get(&name) {
        let next_rev = reg
            .entries
            .get(&existing_id)
            .map_or(1, |e| e.handle.rev.wrapping_add(1));
        reg.order.retain(|&x| x != existing_id);
        reg.order.push(existing_id);
        (existing_id, next_rev)
    } else {
        reg.next_id = reg.next_id.wrapping_add(1);
        let id = reg.next_id;
        reg.by_name.insert(name.clone(), id);
        reg.order.push(id);
        (id, 1)
    };
    let handle = CustomIconId { id, rev };
    reg.entries.insert(
        id,
        CustomIconEntry {
            handle,
            name,
            dark,
            light,
            modes,
            buffers,
            buffer_prefixes,
            extensions,
            tier: spec.tier,
        },
    );
    drop(reg);
    evict_custom_icon_from_caches(id);
    Ok(TabIcon::Custom(handle))
}

/// Remove a custom icon by name from the registry and evict its cached frames.
/// Returns `true` if an icon was removed.
pub fn unregister_custom_icon(name: &str) -> bool {
    let norm = normalize_icon_name(name);
    let Ok(mut reg) = custom_registry().write() else {
        return false;
    };
    let Some(id) = reg.by_name.remove(&norm) else {
        return false;
    };
    reg.entries.remove(&id);
    reg.order.retain(|&x| x != id);
    drop(reg);
    evict_custom_icon_from_caches(id);
    true
}

/// Sorted list of all currently registered custom icon names.
pub fn custom_icon_names() -> Vec<String> {
    let Ok(reg) = custom_registry().read() else {
        return Vec::new();
    };
    let mut names: Vec<String> = reg.entries.values().map(|e| e.name.clone()).collect();
    names.sort();
    names
}

/// All available icon names (built-in canonical names plus registered custom
/// icons, deduplicated and sorted).
pub fn all_icon_names() -> Vec<String> {
    let mut names: Vec<String> = TabIcon::BUILTIN_NAMES
        .iter()
        .map(|&s| s.to_string())
        .collect();
    for custom in custom_icon_names() {
        if !names.contains(&custom) {
            names.push(custom);
        }
    }
    names.sort();
    names
}

fn lookup_custom_icon_by_name(norm: &str) -> Option<TabIcon> {
    let reg = custom_registry().read().ok()?;
    let &id = reg.by_name.get(norm)?;
    reg.entries.get(&id).map(|e| TabIcon::Custom(e.handle))
}

fn lookup_custom_rgba(
    cid: CustomIconId,
    appearance: IconAppearance,
) -> Option<Arc<image::RgbaImage>> {
    let reg = custom_registry().read().ok()?;
    let entry = reg.entries.get(&cid.id)?;
    let img = match appearance {
        IconAppearance::Light => entry.light.as_ref().unwrap_or(&entry.dark),
        IconAppearance::Dark => &entry.dark,
    };
    Some(Arc::clone(img))
}

fn custom_icon_for_mode(mode: &str) -> Option<TabIcon> {
    let norm = normalize_mode_name(mode);
    if norm.is_empty() || norm == "fundamental" {
        return None;
    }
    let reg = custom_registry().read().ok()?;
    for &id in reg.order.iter().rev() {
        if let Some(entry) = reg.entries.get(&id)
            && entry.modes.iter().any(|m| m == &norm)
        {
            return Some(TabIcon::Custom(entry.handle));
        }
    }
    None
}

fn custom_icon_for_buffer_name(bare_name: &str) -> Option<TabIcon> {
    let bare_lower = bare_name.trim().to_ascii_lowercase();
    if bare_lower.is_empty() {
        return None;
    }
    let reg = custom_registry().read().ok()?;
    for &id in reg.order.iter().rev() {
        if let Some(entry) = reg.entries.get(&id)
            && (entry.buffers.iter().any(|r| r.matches(&bare_lower))
                || entry
                    .buffer_prefixes
                    .iter()
                    .any(|p| bare_lower.starts_with(p)))
        {
            return Some(TabIcon::Custom(entry.handle));
        }
    }
    None
}

fn custom_icon_for_path_or_name(path_or_name: &str) -> Option<TabIcon> {
    let file_name = Path::new(path_or_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path_or_name);
    let lower_name = file_name.to_ascii_lowercase();
    let ext = Path::new(&lower_name).extension().and_then(|e| e.to_str());
    let reg = custom_registry().read().ok()?;
    for &id in reg.order.iter().rev() {
        let Some(entry) = reg.entries.get(&id) else {
            continue;
        };
        if entry.extensions.is_empty() {
            continue;
        }
        for pat in &entry.extensions {
            if pat.contains('.') {
                if lower_name == *pat || lower_name.ends_with(&format!(".{pat}")) {
                    return Some(TabIcon::Custom(entry.handle));
                }
            } else if ext == Some(pat.as_str()) {
                return Some(TabIcon::Custom(entry.handle));
            }
        }
    }
    None
}

/// Register or clear (`None`) an explicit title-bar tab visibility tier for a
/// major or special mode name (used by `(define-mode-tab-tier …)` so plugins
/// can opt auxiliary modes down to `companion`/`internal` without needing a
/// custom raster icon).
pub fn register_mode_tab_tier(mode: &str, tier: Option<PluginTabTier>) {
    let norm = normalize_mode_name(mode);
    if norm.is_empty() {
        return;
    }
    if let Ok(mut reg) = custom_registry().write() {
        match tier {
            Some(t) => {
                reg.mode_tiers.insert(norm, t);
            }
            None => {
                reg.mode_tiers.remove(&norm);
            }
        }
    }
}

/// Resolve a plugin-declared tab visibility tier for a buffer from any
/// registered mode tier (`define-mode-tab-tier`) or custom icon whose `modes`,
/// `buffers`, or `buffer_prefixes` match it.
pub fn resolve_custom_tab_tier(
    name: &str,
    major_mode: &str,
    special_mode: Option<&str>,
) -> Option<PluginTabTier> {
    let reg = custom_registry().read().ok()?;
    if reg.entries.is_empty() && reg.mode_tiers.is_empty() {
        return None;
    }
    let sm = special_mode.map(normalize_mode_name);
    let mm = normalize_mode_name(major_mode);
    if let Some(ref s) = sm
        && !s.is_empty()
        && let Some(&tier) = reg.mode_tiers.get(s)
    {
        return Some(tier);
    }
    if !mm.is_empty()
        && mm != "fundamental"
        && let Some(&tier) = reg.mode_tiers.get(&mm)
    {
        return Some(tier);
    }
    let bare_lower = normalize_buffer_name(name).to_ascii_lowercase();

    for &id in reg.order.iter().rev() {
        let Some(entry) = reg.entries.get(&id) else {
            continue;
        };
        let Some(tier) = entry.tier else {
            continue;
        };
        if let Some(ref s) = sm
            && !s.is_empty()
            && entry.modes.iter().any(|m| m == s)
        {
            return Some(tier);
        }
        if !bare_lower.is_empty()
            && (entry.buffers.iter().any(|r| r.matches(&bare_lower))
                || entry
                    .buffer_prefixes
                    .iter()
                    .any(|p| bare_lower.starts_with(p)))
        {
            return Some(tier);
        }
        if !mm.is_empty() && mm != "fundamental" && entry.modes.iter().any(|m| m == &mm) {
            return Some(tier);
        }
    }
    None
}

const ICON_SRC_DIM: u32 = 256;

/// Analytic superellipse signed distance in pixels from the 256×256 squircle
/// boundary (positive inside, negative outside), used for the crisp curved
/// cutout gap between stacked tab icons.
fn squircle_sdf(x: f32, y: f32) -> f32 {
    const RADIUS: f32 = 123.4;
    const EXPONENT: f32 = 3.5;
    let ux = (x - 127.5).abs() / RADIUS;
    let uy = (y - 127.5).abs() / RADIUS;
    if ux == 0.0 && uy == 0.0 {
        return RADIUS;
    }
    let f = (ux.powf(EXPONENT) + uy.powf(EXPONENT)).powf(1.0 / EXPONENT);
    let gx = ux.powf(EXPONENT - 1.0) * f.powf(1.0 - EXPONENT);
    let gy = uy.powf(EXPONENT - 1.0) * f.powf(1.0 - EXPONENT);
    let gmag = gx.hypot(gy).max(1e-6);
    (1.0 - f) * RADIUS / gmag
}

/// Load a 256×256 full-color icon (bundled PNG or registered custom plugin
/// image) as premultiplied RGBA8 scaled to `px_size` for the given `appearance`.
fn load_premultiplied_rgba(
    icon: TabIcon,
    px_size: u32,
    appearance: IconAppearance,
) -> Option<image::RgbaImage> {
    if let TabIcon::Custom(cid) = icon {
        let src = lookup_custom_rgba(cid, appearance)?;
        if src.width() == px_size && src.height() == px_size {
            return Some((*src).clone());
        }
        return Some(image::imageops::resize(
            src.as_ref(),
            px_size,
            px_size,
            image::imageops::FilterType::CatmullRom,
        ));
    }
    let path = icon.asset_path_for(appearance)?;
    let bytes = crate::assets::Assets.load(path).ok().flatten()?;
    let mut rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    for p in rgba.pixels_mut() {
        let a = p[3] as u32;
        p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
        p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
        p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
    }
    if rgba.width() != px_size || rgba.height() != px_size {
        rgba = image::imageops::resize(
            &rgba,
            px_size,
            px_size,
            image::imageops::FilterType::CatmullRom,
        );
    }
    Some(rgba)
}

/// Convert premultiplied RGBA8 into straight BGRA8 in place for GPUI's `RenderImage`.
fn premul_rgba_to_straight_bgra(rgba: &mut image::RgbaImage) {
    for p in rgba.pixels_mut() {
        let a = p[3] as u32;
        let unpremul = |c: u8| {
            (c as u32 * 255 + a / 2)
                .checked_div(a)
                .map_or(0, |v| v.min(255) as u8)
        };
        let (r, g, b) = (unpremul(p[0]), unpremul(p[1]), unpremul(p[2]));
        p[0] = b;
        p[1] = g;
        p[2] = r;
    }
}

/// Bilinear sample of premultiplied RGBA8 at floating-point `(x, y)`.
fn sample_premul_bilinear(img: &image::RgbaImage, x: f32, y: f32) -> [f32; 4] {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let fetch = |ix: i32, iy: i32| -> [f32; 4] {
        if ix < 0 || iy < 0 || ix >= w || iy >= h {
            [0.0; 4]
        } else {
            let p = img.get_pixel(ix as u32, iy as u32);
            [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
        }
    };
    let p00 = fetch(x0, y0);
    let p10 = fetch(x0 + 1, y0);
    let p01 = fetch(x0, y0 + 1);
    let p11 = fetch(x0 + 1, y0 + 1);
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
        p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11,
    ]
}

struct LayerPlacement {
    cx: f32,
    cy: f32,
    target_size: f32,
    opacity: f32,
    cutout_gap_px: f32,
}

/// Composite an upright receding stack layer (`src`) centered at
/// `(placement.cx, placement.cy)` scaled to `placement.target_size` onto
/// premultiplied `dst`:
/// - knocks out a crisp anti-aliased superellipse cutout gap (`cutout_gap_px`)
///   from deeper layers so adjacent icons separate cleanly, even when two
///   stacked buffers share the same icon, and
/// - applies per-layer opacity recession with full card-on-card occlusion so
///   deeper icons never bleed through front icons.
fn composite_stack_layer(
    dst: &mut [[f32; 4]],
    dst_size: (u32, u32),
    src: &image::RgbaImage,
    placement: LayerPlacement,
) {
    let (dst_w, dst_h) = dst_size;
    let LayerPlacement {
        cx,
        cy,
        target_size,
        opacity,
        cutout_gap_px,
    } = placement;
    let src_size = src.width() as f32;
    let inv_scale = src_size / target_size.max(1.0);
    let half_src = (src_size - 1.0) * 0.5;
    let sdf_scale = ICON_SRC_DIM as f32 / target_size.max(1.0);
    let dev_per_sdf = target_size.max(1.0) / ICON_SRC_DIM as f32;
    let half_sdf = (ICON_SRC_DIM as f32 - 1.0) * 0.5;

    // 2×2 supersampling keeps scaled edges and glyphs crisp at non-integer sizes.
    let sample_at = |px: f32, py: f32| -> [f32; 4] {
        let mut acc = [0.0f32; 4];
        for oy in [-0.25f32, 0.25] {
            for ox in [-0.25f32, 0.25] {
                let rx = ((px + ox) - cx) * inv_scale + half_src;
                let ry = ((py + oy) - cy) * inv_scale + half_src;
                let s = sample_premul_bilinear(src, rx, ry);
                acc[0] += s[0];
                acc[1] += s[1];
                acc[2] += s[2];
                acc[3] += s[3];
            }
        }
        [acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25, acc[3] * 0.25]
    };

    for y in 0..dst_h {
        let py = y as f32 + 0.5;
        for x in 0..dst_w {
            let px = x as f32 + 0.5;
            let idx = (y * dst_w + x) as usize;

            // Analytic signed distance from this card's squircle edge in device px
            // (positive inside, negative outside).
            let sx = (px - cx) * sdf_scale + half_sdf;
            let sy = (py - cy) * sdf_scale + half_sdf;
            let sd_dev = squircle_sdf(sx, sy) * dev_per_sdf;

            // 1. Knock out a clean curved gap from deeper icons behind this one.
            if cutout_gap_px > 0.0 && dst[idx][3] > 0.001 {
                let keep_dst = ((-sd_dev - cutout_gap_px) + 0.5).clamp(0.0, 1.0);
                if keep_dst < 1.0 {
                    dst[idx][0] *= keep_dst;
                    dst[idx][1] *= keep_dst;
                    dst[idx][2] *= keep_dst;
                    dst[idx][3] *= keep_dst;
                }
            }

            // Early exit when well outside this icon's silhouette.
            if sd_dev < -1.5 {
                continue;
            }

            let s = sample_at(px, py);
            let cov = s[3] / 255.0;
            if cov <= 0.001 {
                continue;
            }

            // 2. Occluded premultiplied composite: wherever this card covers a pixel
            //    (`cov`), it replaces deeper layers instead of letting them bleed through.
            let inv_cov = 1.0 - cov;
            let d = &mut dst[idx];
            d[0] = (s[0] * opacity + d[0] * inv_cov).min(255.0);
            d[1] = (s[1] * opacity + d[1] * inv_cov).min(255.0);
            d[2] = (s[2] * opacity + d[2] * inv_cov).min(255.0);
            d[3] = (s[3] * opacity + d[3] * inv_cov).min(255.0);
        }
    }
}

/// Shared canvas dimensions `(width, height)` for a receding stack of `count`
/// icons (`1..=2`), scaled from `base_px`. Keeps logical and device aspect
/// ratios identical, with uniform width so tab labels don't shift and clean
/// top/bottom breathing room inside the 32px tab pill.
fn stacked_canvas_dims(base_px: f32, count: usize) -> (f32, f32) {
    match count {
        0 | 1 => (base_px, base_px),
        _ => (base_px.ceil(), (base_px * 1.13).ceil()),
    }
}

/// Composite up to 2 stacked workspace tab icons into one exact 1:1 device-pixel
/// `RenderImage` styled like a macOS Dock receding stack: upright and centered,
/// with the focused icon (`icons[0]`) in front and a receding background icon
/// raised and scaled down behind it, separated by a crisp ~0.9pt cutout gap and
/// gentle occluded opacity recession.
fn load_stacked_tab_icons(
    icons: &[TabIcon],
    device_px: u32,
    appearance: IconAppearance,
) -> Option<Arc<RenderImage>> {
    let device_px = device_px.clamp(8, 256);
    let key_paths: [Option<IconCacheKey>; 2] = [
        icons.first().and_then(|i| i.cache_key(appearance)),
        icons.get(1).and_then(|i| i.cache_key(appearance)),
    ];
    let cache = stacked_icon_cache();
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(key_paths, device_px))
    {
        return Some(hit.clone());
    }

    let count = icons.len().min(2);
    if count == 0 {
        return None;
    }
    if count == 1 {
        return load_scaled_tab_icon(icons[0], device_px, appearance);
    }

    let icon_f = device_px as f32;
    let (cw_f, ch_f) = stacked_canvas_dims(icon_f, count);
    let canvas_w = cw_f as u32;
    let canvas_h = ch_f as u32;
    let cx = cw_f * 0.5;
    let bottom_y = ch_f - icon_f * 0.02;
    // Supersample source PNGs at 2× device_px (clamped to 256) for crisp downscaling.
    let src_px = (device_px * 2).min(256);
    let cutout_gap_px = (icon_f * 0.05).clamp(1.1, 2.2);

    let mut dst = vec![[0.0f32; 4]; (canvas_w * canvas_h) as usize];

    // Precompute per-layer `(scale, top_y, opacity)` from front (0) to back (1).
    let front_scale = 0.86f32;
    let front_top = bottom_y - icon_f * front_scale;
    let layer_spec = |layer_idx: usize| -> (f32, f32, f32) {
        match layer_idx {
            0 => (0.86, front_top, 1.0),
            _ => (0.72, front_top - icon_f * 0.20, 0.88),
        }
    };

    // Paint back-to-front so `icons[0]` (focused buffer) sits in front and the
    // receding buffer shows its own full-color squircle peeking above.
    for layer_idx in (0..count).rev() {
        let src = load_premultiplied_rgba(icons[layer_idx], src_px, appearance)?;
        let (scale, top_y, opacity) = layer_spec(layer_idx);
        let target_size = icon_f * scale;
        let cy = top_y + target_size * 0.5;
        let layer_gap = if layer_idx + 1 < count {
            cutout_gap_px
        } else {
            0.0
        };
        composite_stack_layer(
            &mut dst,
            (canvas_w, canvas_h),
            &src,
            LayerPlacement {
                cx,
                cy,
                target_size,
                opacity,
                cutout_gap_px: layer_gap,
            },
        );
    }

    let mut out = image::RgbaImage::new(canvas_w, canvas_h);
    for (p, src_px) in out.pixels_mut().zip(dst.iter()) {
        p[0] = src_px[0].round().clamp(0.0, 255.0) as u8;
        p[1] = src_px[1].round().clamp(0.0, 255.0) as u8;
        p[2] = src_px[2].round().clamp(0.0, 255.0) as u8;
        p[3] = src_px[3].round().clamp(0.0, 255.0) as u8;
    }
    premul_rgba_to_straight_bgra(&mut out);

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(out)]));
    if let Ok(mut guard) = cache.lock() {
        guard.insert((key_paths, device_px), render_img.clone());
    }
    Some(render_img)
}

/// Decode a 256×256 icon (built-in PNG or custom plugin image) and high-quality
/// downsample in premultiplied alpha to exact `device_px × device_px` device
/// pixels, cached per `(cache_key, device_px)`.
///
/// GPUI's GPU image atlas samples textures with single-level bilinear filtering
/// (no mipmaps), so painting a 256×256 PNG directly into a 44×44 Retina rect
/// produces severe minification aliasing. Prescaling once per DPI to exact 1:1
/// device pixels gives razor-sharp, smooth edges with zero GPU aliasing.
fn load_scaled_tab_icon(
    icon: TabIcon,
    device_px: u32,
    appearance: IconAppearance,
) -> Option<Arc<RenderImage>> {
    let device_px = device_px.clamp(8, 256);
    let cache_key = icon.cache_key(appearance)?;
    let cache = scaled_icon_cache();
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(cache_key, device_px))
    {
        return Some(hit.clone());
    }

    let mut rgba = load_premultiplied_rgba(icon, device_px, appearance)?;
    premul_rgba_to_straight_bgra(&mut rgba);

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    if let Ok(mut guard) = cache.lock() {
        guard.insert((cache_key, device_px), render_img.clone());
    }
    Some(render_img)
}

/// Render a full-color squircle tab icon as a fixed-size GPUI image element,
/// rasterized at exact 1:1 device pixels for the window's live scale factor and
/// selecting theme-adaptive variants for the active dark or light theme.
pub fn render_tab_icon(icon: TabIcon, size_px: f32, dimmed: bool) -> AnyElement {
    let source = ImageSource::Custom(Arc::new(move |window, cx| {
        let device_px = (size_px * window.scale_factor()).round().max(8.0) as u32;
        let appearance = IconAppearance::from_context(window, cx);
        load_scaled_tab_icon(icon, device_px, appearance).map(Ok)
    }));
    let mut el = gpui::img(source)
        .size(px(size_px))
        .flex_none()
        .object_fit(ObjectFit::Contain);
    if dimmed {
        el = el.opacity(0.55);
    }
    el.into_any_element()
}

/// Render a single full-color squircle icon (when `icons.len() <= 1`) or a
/// receding stack of up to 2 upright icons (styled like a macOS Dock stack,
/// with the focused buffer's icon in front and the companion icon raised and
/// slightly smaller behind it), selecting theme-adaptive variants for the
/// active dark or light theme.
pub fn render_stacked_tab_icons(icons: &[TabIcon], size_px: f32, dimmed: bool) -> AnyElement {
    if icons.len() <= 1 {
        return render_tab_icon(
            icons.first().copied().unwrap_or(TabIcon::File),
            size_px,
            dimmed,
        );
    }
    let stack: Vec<TabIcon> = icons.iter().copied().take(2).collect();
    let count = stack.len();
    let (logical_w, logical_h) = stacked_canvas_dims(size_px, count);
    let source = ImageSource::Custom(Arc::new(move |window, cx| {
        let device_px = (size_px * window.scale_factor()).round().max(8.0) as u32;
        let appearance = IconAppearance::from_context(window, cx);
        load_stacked_tab_icons(&stack, device_px, appearance).map(Ok)
    }));
    let mut el = gpui::img(source)
        .w(px(logical_w))
        .h(px(logical_h))
        .flex_none()
        .object_fit(ObjectFit::Contain);
    if dimmed {
        el = el.opacity(0.55);
    }
    el.into_any_element()
}

/// Buffer metadata used to choose a [`TabIcon`]. Works uniformly for local
/// documents, remote proxy documents, and remote multiplexer buffer summaries.
#[derive(Debug, Default)]
pub struct TabIconInput<'a> {
    pub name: &'a str,
    pub path: Option<&'a str>,
    pub major_mode: &'a str,
    pub special_mode: Option<&'a str>,
    pub is_terminal: bool,
    pub is_prose: bool,
    pub is_grid: bool,
    pub is_hex: bool,
    pub active_agent: Option<AiAgent>,
    /// Explicit per-buffer icon name override (set via `(set-buffer-icon …)`).
    pub explicit_icon: Option<&'a str>,
}

/// Strip a leading multiplexer `host:` prefix and any trailing `<N>` buffer
/// uniquifier so icon detection sees the underlying buffer/file name.
fn normalize_buffer_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let bare = trimmed
        .split_once(':')
        .filter(|(host, rest)| {
            !host.is_empty()
                && !rest.is_empty()
                && !host.contains('/')
                && !host.contains('\\')
                && !host.starts_with('*')
                && !host.contains(char::is_whitespace)
        })
        .map_or(trimmed, |(_, rest)| rest);
    bare.rsplit_once('<')
        .filter(|(_, suffix)| {
            suffix.ends_with('>')
                && suffix.len() > 1
                && suffix[..suffix.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit())
        })
        .map_or(bare, |(prefix, _)| prefix)
}

fn icon_from_special_or_mode(mode: &str) -> Option<TabIcon> {
    let lower = mode.trim().to_ascii_lowercase();
    let base = lower.strip_suffix("-mode").unwrap_or(&lower);
    if base.is_empty() || base == "fundamental" {
        return None;
    }

    if base == "term" || base == "shell" || base == "eshell" || base == "comint" {
        return Some(TabIcon::Terminal);
    }
    if base == "grid" {
        return Some(TabIcon::Grid);
    }
    if base == "hex" || base == "hexl" {
        return Some(TabIcon::Hex);
    }
    if base.starts_with("magit") || base.starts_with("git") || base == "diff" || base == "ediff" {
        return Some(TabIcon::Git);
    }
    if base.starts_with("dired") || base == "wdired" {
        return Some(TabIcon::Folder);
    }
    if base == "org" || base.starts_with("org-") {
        return Some(TabIcon::Org);
    }
    if base == "grep" || base == "occur" || base == "diagnostics" || base.starts_with("results") {
        return Some(TabIcon::Search);
    }
    if base.starts_with("skim") || base == "feeds" || base == "eww" {
        return Some(TabIcon::Web);
    }
    if base == "help" || base == "apropos" || base == "latex" || base == "typst" {
        return Some(TabIcon::Help);
    }
    if base == "compile" || base == "compilation" || base.starts_with("dap") {
        return Some(TabIcon::Debug);
    }
    if base == "plot" || base == "mermaid" {
        return Some(TabIcon::Image);
    }
    if base == "welcome"
        || base == "multiplexer"
        || base == "vundo"
        || base == "ibuffer"
        || base == "anvil"
    {
        return Some(TabIcon::Macros);
    }

    match base {
        "rust" => Some(TabIcon::Rust),
        "python" => Some(TabIcon::Python),
        "typescript" | "tsx" => Some(TabIcon::TypeScript),
        "javascript" | "jsx" => Some(TabIcon::JavaScript),
        "scheme" | "steel" | "macros-steel" | "racket" | "clojure" | "lisp" | "emacs-lisp" => {
            Some(TabIcon::Scheme)
        }
        "c" => Some(TabIcon::C),
        "cpp" | "c++" => Some(TabIcon::Cpp),
        "go" | "golang" => Some(TabIcon::Go),
        "zig" => Some(TabIcon::Zig),
        "java" => Some(TabIcon::Java),
        "ruby" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "swift" => Some(TabIcon::Swift),
        "csharp" | "c#" => Some(TabIcon::CSharp),
        "kotlin" => Some(TabIcon::Kotlin),
        "php" => Some(TabIcon::Php),
        "nix" => Some(TabIcon::Nix),
        "elixir" => Some(TabIcon::Elixir),
        "haskell" => Some(TabIcon::Haskell),
        "ocaml" => Some(TabIcon::OCaml),
        "r" => Some(TabIcon::R),
        "scala" => Some(TabIcon::Scala),
        "bash" | "sh" | "zsh" | "fish" | "powershell" => Some(TabIcon::Shell),
        "dockerfile" | "docker" => Some(TabIcon::Docker),
        "html" | "xml" => Some(TabIcon::Html),
        "css" | "scss" | "sass" => Some(TabIcon::Css),
        "json" | "jsonc" => Some(TabIcon::Json),
        "yaml" | "yml" => Some(TabIcon::Yaml),
        "toml" => Some(TabIcon::Toml),
        "ini" | "conf" | "makefile" | "hcl" | "terraform" => Some(TabIcon::Config),
        "sql" => Some(TabIcon::Sql),
        "markdown" | "gfm" | "md" => Some(TabIcon::Markdown),
        "prose" | "writer" => Some(TabIcon::Prose),
        "text" => Some(TabIcon::Text),
        "dart" | "perl" | "erlang" | "julia" | "nim" | "vue" | "svelte" | "astro" | "graphql"
        | "protobuf" | "gleam" | "odin" | "groovy" | "cmake" | "wgsl" | "glsl" => {
            Some(TabIcon::Code)
        }
        _ => None,
    }
}

fn icon_from_special_buffer_name(bare_name: &str) -> Option<TabIcon> {
    let lower = bare_name.to_ascii_lowercase();
    if !(lower.starts_with('*') && lower.ends_with('*') && lower.len() > 2) {
        return None;
    }
    let inner = &lower[1..lower.len() - 1];
    if inner.starts_with("magit") || inner.starts_with("ediff") || inner.starts_with("diff") {
        return Some(TabIcon::Git);
    }
    if inner.starts_with("dired") {
        return Some(TabIcon::Folder);
    }
    if inner.starts_with("org") {
        return Some(TabIcon::Org);
    }
    if inner.starts_with("grep")
        || inner.starts_with("occur")
        || inner.starts_with("diagnostics")
        || inner.starts_with("xref")
    {
        return Some(TabIcon::Search);
    }
    if inner.starts_with("skim") || inner.starts_with("feeds") {
        return Some(TabIcon::Web);
    }
    if inner == "help"
        || inner == "apropos"
        || inner == "bindings"
        || inner == "licenses"
        || inner.starts_with("register")
    {
        return Some(TabIcon::Help);
    }
    if inner.starts_with("compilation") || inner.starts_with("dap") || inner.starts_with("test") {
        return Some(TabIcon::Debug);
    }
    if inner.starts_with("plot") {
        return Some(TabIcon::Image);
    }
    if inner.starts_with("terminal") || inner == "shell" || inner == "eshell" {
        return Some(TabIcon::Terminal);
    }
    if matches!(
        inner,
        "scratch" | "messages" | "welcome" | "anvil" | "ibuffer" | "multiplexer" | "vundo"
    ) {
        return Some(TabIcon::Macros);
    }
    None
}

fn icon_from_filename_or_ext(path_or_name: &str) -> Option<TabIcon> {
    let file_name = Path::new(path_or_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path_or_name);
    let lower_name = file_name.to_ascii_lowercase();

    // Well-known extensionless filenames, container files, & dotfiles.
    if matches!(
        lower_name.as_str(),
        "dockerfile"
            | "containerfile"
            | ".dockerignore"
            | "docker-compose.yml"
            | "docker-compose.yaml"
            | "compose.yml"
            | "compose.yaml"
    ) || lower_name.starts_with("dockerfile.")
        || lower_name.starts_with("containerfile.")
        || (lower_name.starts_with("docker-compose.")
            && (lower_name.ends_with(".yml") || lower_name.ends_with(".yaml")))
        || (lower_name.starts_with("compose.")
            && (lower_name.ends_with(".yml") || lower_name.ends_with(".yaml")))
    {
        return Some(TabIcon::Docker);
    }

    match lower_name.as_str() {
        "makefile" | "gnumakefile" | "justfile" | "cmakelists.txt" | "cargo.lock"
        | "flake.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | ".gitignore"
        | ".gitattributes" | ".gitmodules" | ".editorconfig" | ".env" | ".env.local"
        | "rust-toolchain" => {
            return Some(TabIcon::Config);
        }
        "dune" | "dune-project" | "dune-workspace" => return Some(TabIcon::Scheme),
        _ => {}
    }

    let ext = Path::new(&lower_name)
        .extension()
        .and_then(|e| e.to_str())?;
    match ext {
        "rs" => Some(TabIcon::Rust),
        "py" | "pyi" | "pyw" => Some(TabIcon::Python),
        "ts" | "tsx" | "mts" | "cts" => Some(TabIcon::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => Some(TabIcon::JavaScript),
        "scm" | "ss" | "sld" | "sls" | "steel" | "rkt" | "clj" | "cljs" | "cljc" | "edn" | "el"
        | "lisp" | "lsp" => Some(TabIcon::Scheme),
        "c" | "h" => Some(TabIcon::C),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Some(TabIcon::Cpp),
        "go" => Some(TabIcon::Go),
        "zig" => Some(TabIcon::Zig),
        "java" => Some(TabIcon::Java),
        "rb" | "rake" | "gemspec" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "swift" => Some(TabIcon::Swift),
        "cs" | "csx" => Some(TabIcon::CSharp),
        "kt" | "kts" => Some(TabIcon::Kotlin),
        "php" | "phtml" => Some(TabIcon::Php),
        "nix" => Some(TabIcon::Nix),
        "ex" | "exs" => Some(TabIcon::Elixir),
        "hs" | "lhs" => Some(TabIcon::Haskell),
        "ml" | "mli" => Some(TabIcon::OCaml),
        "r" | "rmd" => Some(TabIcon::R),
        "scala" | "sc" | "sbt" => Some(TabIcon::Scala),
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "psd1" | "bat" | "cmd" => {
            Some(TabIcon::Shell)
        }
        "dockerfile" | "containerfile" => Some(TabIcon::Docker),
        "html" | "htm" | "xhtml" | "xml" | "plist" | "wxs" | "wxi" => Some(TabIcon::Html),
        "css" | "scss" | "sass" | "less" => Some(TabIcon::Css),
        "json" | "jsonc" | "json5" => Some(TabIcon::Json),
        "yaml" | "yml" => Some(TabIcon::Yaml),
        "toml" => Some(TabIcon::Toml),
        "ini" | "cfg" | "conf" | "env" | "lock" | "properties" | "desktop" | "tf" | "tfvars"
        | "hcl" | "nomad" => Some(TabIcon::Config),
        "sql" | "sqlite" | "db" => Some(TabIcon::Sql),
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" => Some(TabIcon::Markdown),
        "org" => Some(TabIcon::Org),
        "csv" | "tsv" | "tab" | "psv" | "xlsx" | "xls" => Some(TabIcon::Grid),
        "diff" | "patch" => Some(TabIcon::Git),
        "tex" | "sty" | "cls" | "typ" | "rst" | "adoc" => Some(TabIcon::Help),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "icns" | "bmp" | "mmd"
        | "mermaid" => Some(TabIcon::Image),
        "txt" | "text" | "log" => Some(TabIcon::Text),
        "bin" | "wasm" | "o" | "so" | "dylib" | "dll" | "exe" | "a" | "class" => Some(TabIcon::Hex),
        "dart" | "v" | "sv" | "nim" | "erl" | "hrl" | "jl" | "pl" | "pm" | "vue" | "svelte"
        | "astro" | "graphql" | "gql" | "proto" | "gleam" | "odin" | "groovy" | "gradle"
        | "prisma" | "sol" | "wgsl" | "glsl" | "hlsl" | "metal" | "cmake" => Some(TabIcon::Code),
        _ => None,
    }
}

/// Resolve the [`TabIcon`] for a buffer from its live metadata.
pub fn resolve_tab_icon(input: TabIconInput<'_>) -> TabIcon {
    // 0. Explicit per-buffer override (`(set-buffer-icon …)`), accepting both
    //    plugin-registered custom icon names and built-in icon names.
    if let Some(explicit) = input.explicit_icon
        && let Some(icon) = TabIcon::from_name(explicit)
    {
        return icon;
    }

    // 1. Terminal buffers: prefer the active AI coding agent's real brand icon,
    //    then fall back to the generic terminal squircle.
    if input.is_terminal {
        if let Some(agent) = input
            .active_agent
            .or_else(|| detect_agent_from_buffer_name(input.name))
        {
            return TabIcon::from_agent(agent);
        }
        return TabIcon::Terminal;
    }

    // 2. First-class non-text / rich-view buffer kinds.
    if input.is_prose {
        return TabIcon::Prose;
    }
    if input.is_grid {
        return TabIcon::Grid;
    }
    if input.is_hex {
        return TabIcon::Hex;
    }

    // 3. Explicit special mode (plugin-defined first, then built-in e.g. magit, dired).
    if let Some(special) = input.special_mode {
        if let Some(icon) = custom_icon_for_mode(special) {
            return icon;
        }
        if let Some(icon) = icon_from_special_or_mode(special) {
            return icon;
        }
    }

    let bare_name = normalize_buffer_name(input.name);

    // 4. Buffer name rules (plugin-defined first, then built-in `*...*` buffers).
    if let Some(icon) = custom_icon_for_buffer_name(bare_name) {
        return icon;
    }
    if let Some(icon) = icon_from_special_buffer_name(bare_name) {
        return icon;
    }

    // 5. File path / buffer filename extension (plugin-defined first, then built-in).
    if let Some(path) = input.path {
        if let Some(icon) = custom_icon_for_path_or_name(path) {
            return icon;
        }
        if let Some(icon) = icon_from_filename_or_ext(path) {
            return icon;
        }
    }
    if let Some(icon) = custom_icon_for_path_or_name(bare_name) {
        return icon;
    }
    if let Some(icon) = icon_from_filename_or_ext(bare_name) {
        return icon;
    }

    // 6. Major mode fallback (plugin-defined first, then built-in e.g. `M-x rust-mode`).
    if let Some(icon) = custom_icon_for_mode(input.major_mode) {
        return icon;
    }
    if let Some(icon) = icon_from_special_or_mode(input.major_mode) {
        return icon;
    }

    TabIcon::File
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn every_tab_icon_asset_exists_and_decodes_at_high_resolution() {
        let registry = Arc::new(gpui::AssetRegistry::from(crate::assets::Assets));
        let renderer = gpui::SvgRenderer::new(registry.clone());
        for &icon in TabIcon::ALL {
            for appearance in [IconAppearance::Dark, IconAppearance::Light] {
                let path = icon
                    .asset_path_for(appearance)
                    .expect("bundled icon must have an asset path");
                let bytes = registry
                    .load(path)
                    .unwrap_or_else(|| panic!("missing bundled tab icon asset: {path}"));
                let gpui_img = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.into_owned());
                let decoded = gpui_img
                    .to_image_data(renderer.clone())
                    .unwrap_or_else(|e| panic!("failed to decode PNG {path}: {e}"));
                let size = decoded.size(0);
                assert_eq!(
                    (size.width.0, size.height.0),
                    (256, 256),
                    "unexpected resolution for {path}: {size:?}"
                );
                // Verify 1:1 Retina prescaling succeeds and returns exact device pixels.
                let scaled = load_scaled_tab_icon(icon, 44, appearance)
                    .unwrap_or_else(|| panic!("failed to prescale {path} to 44px"));
                assert_eq!((scaled.size(0).width.0, scaled.size(0).height.0), (44, 44));
            }
        }

        // Verify full-color icons preserve color channels (non-monochrome).
        let rust_px = load_premultiplied_rgba(TabIcon::Rust, 44, IconAppearance::Dark).unwrap();
        assert!(
            rust_px.pixels().any(|p| p[3] > 200 && p[0] != p[2]),
            "expected full-color non-monochrome pixels in rust icon"
        );

        // Verify receding stack icon compositing for 2-panel and 3+-panel
        // (capped at 2) workspaces.
        let two = load_stacked_tab_icons(
            &[TabIcon::Terminal, TabIcon::Antigravity],
            44,
            IconAppearance::Dark,
        )
        .unwrap();
        assert_eq!(two.size(0).width.0, 44);
        assert!(two.size(0).height.0 > 44);
        // 3+ icons cap to the first 2 icons.
        let three = load_stacked_tab_icons(
            &[TabIcon::Terminal, TabIcon::Antigravity, TabIcon::Rust],
            44,
            IconAppearance::Dark,
        )
        .unwrap();
        assert_eq!(three.size(0), two.size(0));
        assert_eq!(three.as_bytes(0), two.as_bytes(0));
        // Receding icon shows a raised top crown at reduced occluded opacity
        // (< 255) separated from the front icon (alpha == 255) by a crisp
        // transparent cutout gap.
        let bytes = two.as_bytes(0).unwrap();
        let alpha_at = |x: u32, y: u32| -> u8 { bytes[((y * 44 + x) * 4 + 3) as usize] };
        let back_a = alpha_at(22, 6);
        let gap_a = alpha_at(22, 10);
        let front_a = alpha_at(22, 30);
        assert!(
            back_a > 200 && back_a < 245 && front_a == 255,
            "expected receding occluded alpha back < front == 255, got back={back_a} front={front_a}"
        );
        assert_eq!(
            gap_a, 0,
            "expected crisp transparent cutout gap between layers, got gap={gap_a}"
        );
    }

    #[test]
    fn macros_icon_uses_light_variant_in_light_mode() {
        assert_eq!(
            TabIcon::Macros.asset_path_for(IconAppearance::Dark),
            Some("icons/tabs/macros.png")
        );
        assert_eq!(
            TabIcon::Macros.asset_path_for(IconAppearance::Light),
            Some("icons/tabs/macros-light.png")
        );

        let dark_px = load_premultiplied_rgba(TabIcon::Macros, 44, IconAppearance::Dark).unwrap();
        let light_px = load_premultiplied_rgba(TabIcon::Macros, 44, IconAppearance::Light).unwrap();

        // Sample the squircle background surface near the top center (away from the `()` glyph).
        let dark_bg = dark_px.get_pixel(22, 5);
        let light_bg = light_px.get_pixel(22, 5);
        assert!(
            dark_bg[0] < 100 && dark_bg[1] < 100 && dark_bg[2] < 110,
            "expected dark Macros squircle surface in dark mode, got {dark_bg:?}"
        );
        assert!(
            light_bg[0] > 210 && light_bg[1] > 210 && light_bg[2] > 210,
            "expected light Macros squircle surface in light mode, got {light_bg:?}"
        );
        // Light variant preserves the colored viridis `()` parentheses glyph.
        assert!(
            light_px
                .pixels()
                .any(|p| p[3] > 200 && p[0].abs_diff(p[2]) > 40),
            "expected full-color viridis glyph pixels in light Macros icon"
        );

        // Stacked icons containing Macros produce distinct outputs in dark vs light mode.
        let stacked_dark =
            load_stacked_tab_icons(&[TabIcon::Macros, TabIcon::Rust], 44, IconAppearance::Dark)
                .unwrap();
        let stacked_light =
            load_stacked_tab_icons(&[TabIcon::Macros, TabIcon::Rust], 44, IconAppearance::Light)
                .unwrap();
        assert_ne!(stacked_dark.as_bytes(0), stacked_light.as_bytes(0));
    }

    #[test]
    fn icon_appearance_tracks_theme_dark_and_light_changes() {
        let mut theme = Theme::default();
        theme.set("title-bar-bg", crate::theme::rgb(0x242426));
        assert_eq!(IconAppearance::from_theme(&theme), IconAppearance::Dark);

        theme.set("title-bar-bg", crate::theme::rgb(0xececee));
        assert_eq!(IconAppearance::from_theme(&theme), IconAppearance::Light);

        // Falls back to `background` when `title-bar-bg` is absent.
        let mut bg_only = Theme::default();
        bg_only.set("background", crate::theme::rgb(0xfcfcfc));
        assert_eq!(IconAppearance::from_theme(&bg_only), IconAppearance::Light);
        bg_only.set("background", crate::theme::rgb(0x18181a));
        assert_eq!(IconAppearance::from_theme(&bg_only), IconAppearance::Dark);
    }

    #[test]
    fn resolves_ai_agents_for_local_and_remote_terminals() {
        for (agent, expected, name) in [
            (
                AiAgent::Antigravity,
                TabIcon::Antigravity,
                "Antigravity · add icons",
            ),
            (AiAgent::Claude, TabIcon::Claude, "Claude · fix tests"),
            (AiAgent::Cursor, TabIcon::Cursor, "Cursor · refactor"),
            (AiAgent::Codex, TabIcon::Codex, "Codex · audit"),
            (AiAgent::Gemini, TabIcon::Gemini, "Gemini · explain"),
            (AiAgent::Copilot, TabIcon::Copilot, "Copilot · review"),
            (AiAgent::Aider, TabIcon::Aider, "Aider · patch"),
            (AiAgent::OpenCode, TabIcon::OpenCode, "OpenCode · build"),
        ] {
            // Direct live process detection (even if buffer was renamed).
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name: "my-custom-term",
                    is_terminal: true,
                    active_agent: Some(agent),
                    ..Default::default()
                }),
                expected
            );
            // Remote / buffer-name detection (including multiplexer host prefix & uniquifier).
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name: &format!("devbox:{name}<2>"),
                    is_terminal: true,
                    ..Default::default()
                }),
                expected
            );
        }

        // Plain interactive shell terminal falls back to Terminal icon.
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "zsh · cargo test",
                is_terminal: true,
                ..Default::default()
            }),
            TabIcon::Terminal
        );
    }

    #[test]
    fn resolves_common_file_types_and_special_buffers() {
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "main.rs",
                major_mode: "rust",
                ..Default::default()
            }),
            TabIcon::Rust
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "app.tsx<2>",
                major_mode: "tsx",
                ..Default::default()
            }),
            TabIcon::TypeScript
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "init.scm",
                major_mode: "scheme",
                ..Default::default()
            }),
            TabIcon::Scheme
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "Cargo.toml",
                ..Default::default()
            }),
            TabIcon::Toml
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: ".editorconfig",
                ..Default::default()
            }),
            TabIcon::Config
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "notes.md",
                major_mode: "prose-mode",
                is_prose: true,
                ..Default::default()
            }),
            TabIcon::Prose
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "notes.md",
                major_mode: "markdown",
                ..Default::default()
            }),
            TabIcon::Markdown
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "build.sh",
                major_mode: "bash",
                ..Default::default()
            }),
            TabIcon::Shell
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*shell*",
                special_mode: Some("shell-mode"),
                ..Default::default()
            }),
            TabIcon::Terminal
        );
        for docker_name in [
            "Dockerfile",
            "Dockerfile.prod",
            "Containerfile",
            "docker-compose.yml",
            "docker-compose.override.yaml",
            "compose.yaml",
            ".dockerignore",
        ] {
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name: docker_name,
                    ..Default::default()
                }),
                TabIcon::Docker,
                "expected Docker icon for {docker_name}"
            );
        }
        for (name, expected) in [
            ("ci.yml", TabIcon::Yaml),
            ("nfpm.yaml", TabIcon::Yaml),
            ("App.swift", TabIcon::Swift),
            ("Program.cs", TabIcon::CSharp),
            ("Main.kt", TabIcon::Kotlin),
            ("index.php", TabIcon::Php),
            ("flake.nix", TabIcon::Nix),
            ("app.ex", TabIcon::Elixir),
            ("Main.hs", TabIcon::Haskell),
            ("lexer.ml", TabIcon::OCaml),
            ("analysis.R", TabIcon::R),
            ("Build.scala", TabIcon::Scala),
            ("build.sbt", TabIcon::Scala),
            ("App.vue", TabIcon::Code),
            ("Page.svelte", TabIcon::Code),
            ("schema.graphql", TabIcon::Code),
            ("service.proto", TabIcon::Code),
            ("main.tf", TabIcon::Config),
        ] {
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name,
                    ..Default::default()
                }),
                expected,
                "unexpected icon for {name}"
            );
        }
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "data.csv",
                is_grid: true,
                ..Default::default()
            }),
            TabIcon::Grid
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "firmware.bin",
                is_hex: true,
                ..Default::default()
            }),
            TabIcon::Hex
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*magit*",
                special_mode: Some("magit-status"),
                ..Default::default()
            }),
            TabIcon::Git
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*dired*",
                special_mode: Some("dired-mode"),
                ..Default::default()
            }),
            TabIcon::Folder
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*scratch*",
                major_mode: "scheme",
                ..Default::default()
            }),
            TabIcon::Macros
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "[No Name]",
                major_mode: "fundamental",
                ..Default::default()
            }),
            TabIcon::File
        );
    }

    #[test]
    fn tab_icon_from_name_parses_variants_and_aliases() {
        assert_eq!(TabIcon::from_name("file"), Some(TabIcon::File));
        assert_eq!(TabIcon::from_name("Terminal"), Some(TabIcon::Terminal));
        assert_eq!(TabIcon::from_name("spreadsheet"), Some(TabIcon::Grid));
        assert_eq!(TabIcon::from_name(":grid"), Some(TabIcon::Grid));
        assert_eq!(TabIcon::from_name("scratch"), Some(TabIcon::Macros));
        assert_eq!(TabIcon::from_name("claude"), Some(TabIcon::Claude));
        assert_eq!(TabIcon::from_name("agy"), Some(TabIcon::Antigravity));
        assert_eq!(TabIcon::from_name("magit"), Some(TabIcon::Git));
        assert_eq!(TabIcon::from_name("dired"), Some(TabIcon::Folder));
        assert_eq!(TabIcon::from_name("browser"), Some(TabIcon::Web));
        assert_eq!(TabIcon::from_name("writer"), Some(TabIcon::Prose));
        assert_eq!(TabIcon::from_name("prose"), Some(TabIcon::Prose));
        assert_eq!(TabIcon::from_name("shell"), Some(TabIcon::Shell));
        assert_eq!(TabIcon::from_name("bash"), Some(TabIcon::Shell));
        assert_eq!(TabIcon::from_name("docker"), Some(TabIcon::Docker));
        assert_eq!(TabIcon::from_name("yaml"), Some(TabIcon::Yaml));
        assert_eq!(TabIcon::from_name("toml"), Some(TabIcon::Toml));
        assert_eq!(TabIcon::from_name("swift"), Some(TabIcon::Swift));
        assert_eq!(TabIcon::from_name("c#"), Some(TabIcon::CSharp));
        assert_eq!(TabIcon::from_name("kotlin"), Some(TabIcon::Kotlin));
        assert_eq!(TabIcon::from_name("php"), Some(TabIcon::Php));
        assert_eq!(TabIcon::from_name("nix"), Some(TabIcon::Nix));
        assert_eq!(TabIcon::from_name("elixir"), Some(TabIcon::Elixir));
        assert_eq!(TabIcon::from_name("haskell"), Some(TabIcon::Haskell));
        assert_eq!(TabIcon::from_name("ocaml"), Some(TabIcon::OCaml));
        assert_eq!(TabIcon::from_name("r"), Some(TabIcon::R));
        assert_eq!(TabIcon::from_name("scala"), Some(TabIcon::Scala));
        assert_eq!(TabIcon::from_name("unknown-icon-xyz"), None);
    }

    fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        img.save_with_format(path, image::ImageFormat::Png)
            .expect("write test PNG");
    }

    struct CustomIconGuard(String);
    impl Drop for CustomIconGuard {
        fn drop(&mut self) {
            unregister_custom_icon(&self.0);
        }
    }

    #[test]
    fn custom_plugin_icon_decodes_masks_scales_stacks_and_reloads() {
        let dir =
            std::env::temp_dir().join(format!("macros-custom-icon-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dark_path = dir.join("k8s-dark.png");
        let light_path = dir.join("k8s-light.png");
        let updated_path = dir.join("k8s-v2.png");
        write_solid_png(&dark_path, 64, 64, [30, 80, 220, 255]);
        write_solid_png(&light_path, 64, 32, [235, 240, 250, 255]);
        write_solid_png(&updated_path, 64, 64, [20, 190, 90, 255]);

        let icon_name = "test-plugin-k8s-render";
        let _guard = CustomIconGuard(icon_name.to_string());

        let icon = register_custom_icon(CustomIconSpec {
            name: icon_name.into(),
            path: dark_path.clone(),
            light_path: Some(light_path.clone()),
            squircle: true,
            modes: vec!["test-k8s-mode".into()],
            buffers: vec!["*test-k8s*".into(), "*test-k8s-*".into()],
            buffer_prefixes: vec!["*test-k8s:".into()],
            extensions: vec!["testkube".into(), "testk8s.yaml".into()],
            tier: Some(PluginTabTier::Primary),
        })
        .expect("custom icon registration should succeed");

        assert!(matches!(icon, TabIcon::Custom(_)));
        assert_eq!(TabIcon::from_name(icon_name), Some(icon));
        assert_eq!(TabIcon::from_name(&format!(":{icon_name}")), Some(icon));
        assert!(custom_icon_names().contains(&icon_name.to_string()));
        assert!(all_icon_names().contains(&icon_name.to_string()));

        // Squircle masking makes extreme corners transparent while keeping center opaque.
        let dark_px = load_premultiplied_rgba(icon, 44, IconAppearance::Dark).unwrap();
        assert_eq!(dark_px.get_pixel(0, 0)[3], 0, "corner should be masked out");
        let center_dark = dark_px.get_pixel(22, 22);
        assert_eq!(center_dark[3], 255);
        assert!(center_dark[2] > 200 && center_dark[0] < 60);

        // Light variant is non-square (64x32), so letterboxed vertically inside 256x256.
        let light_px = load_premultiplied_rgba(icon, 44, IconAppearance::Light).unwrap();
        let center_light = light_px.get_pixel(22, 22);
        assert!(center_light[0] > 210 && center_light[1] > 210 && center_light[2] > 220);
        assert_eq!(
            light_px.get_pixel(22, 2)[3],
            0,
            "non-square light icon should preserve aspect ratio with transparent vertical padding"
        );

        // 1:1 Retina scaling and mixed custom + built-in receding stack compositing work.
        let scaled = load_scaled_tab_icon(icon, 44, IconAppearance::Dark).unwrap();
        assert_eq!((scaled.size(0).width.0, scaled.size(0).height.0), (44, 44));
        let stacked =
            load_stacked_tab_icons(&[icon, TabIcon::Terminal], 44, IconAppearance::Dark).unwrap();
        assert_eq!(stacked.size(0).width.0, 44);
        assert!(stacked.size(0).height.0 > 44);

        // Resolution across special mode, exact/wildcard/prefix buffer names, extensions, major mode, and explicit override.
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*other*",
                special_mode: Some("test-k8s-mode"),
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "devbox:*test-k8s*<2>",
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*test-k8s-pods*",
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*test-k8s: default*",
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "cluster.testkube",
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "deploy.testk8s.yaml",
                path: Some("/tmp/deploy.testk8s.yaml"),
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "[No Name]",
                major_mode: "test-k8s",
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "main.rs",
                major_mode: "rust",
                explicit_icon: Some(icon_name),
                ..Default::default()
            }),
            icon
        );
        assert_eq!(
            resolve_custom_tab_tier("*test-k8s-pods*", "fundamental", None),
            Some(PluginTabTier::Primary)
        );
        assert_eq!(
            resolve_custom_tab_tier("*unmatched*", "fundamental", Some("test-k8s-mode")),
            Some(PluginTabTier::Primary)
        );

        // Live reload under the same name bumps revision and updates rendered pixels.
        let reloaded = register_custom_icon(CustomIconSpec {
            name: icon_name.into(),
            path: updated_path,
            light_path: None,
            squircle: true,
            modes: vec!["test-k8s-mode".into()],
            buffers: vec![],
            buffer_prefixes: vec![],
            extensions: vec![],
            tier: None,
        })
        .unwrap();
        assert_ne!(reloaded, icon, "re-registering should bump revision");
        let reloaded_px = load_premultiplied_rgba(reloaded, 44, IconAppearance::Dark).unwrap();
        let center_v2 = reloaded_px.get_pixel(22, 22);
        assert!(
            center_v2[1] > 160 && center_v2[2] < 120,
            "expected green pixels after reload, got {center_v2:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_icon_registration_validates_inputs() {
        let dir =
            std::env::temp_dir().join(format!("macros-custom-icon-err-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad_bytes = dir.join("corrupt.png");
        std::fs::write(&bad_bytes, b"not an image").unwrap();

        assert!(
            register_custom_icon(CustomIconSpec {
                name: "   ".into(),
                path: bad_bytes.clone(),
                light_path: None,
                squircle: true,
                modes: vec![],
                buffers: vec![],
                buffer_prefixes: vec![],
                extensions: vec![],
                tier: None,
            })
            .is_err()
        );
        assert!(
            register_custom_icon(CustomIconSpec {
                name: "test-missing-icon".into(),
                path: dir.join("does-not-exist.png"),
                light_path: None,
                squircle: true,
                modes: vec![],
                buffers: vec![],
                buffer_prefixes: vec![],
                extensions: vec![],
                tier: None,
            })
            .is_err()
        );
        assert!(
            register_custom_icon(CustomIconSpec {
                name: "test-corrupt-icon".into(),
                path: bad_bytes,
                light_path: None,
                squircle: true,
                modes: vec![],
                buffers: vec![],
                buffer_prefixes: vec![],
                extensions: vec![],
                tier: None,
            })
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
