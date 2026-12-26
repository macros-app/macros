//! Solid-background squircle tab icons for title-bar tabs, the workspace buffer
//! switcher, and per-buffer title headers.
//!
//! Each [`TabIcon`] resolves to a full-color 256×256 squircle PNG bundled under
//! `assets/icons/tabs/` and rendered via `gpui::img`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    AnyElement, AssetSource, ImageSource, IntoElement, ObjectFit, RenderImage, Styled, StyledImage,
    px,
};

use crate::terminal_name::{AiAgent, detect_agent_from_buffer_name};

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
    Html,
    Css,
    Json,
    Config,
    Sql,
    Markdown,
    Org,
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
        Self::Html,
        Self::Css,
        Self::Json,
        Self::Config,
        Self::Sql,
        Self::Markdown,
        Self::Org,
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

    /// Embedded asset path inside `assets/` for GPUI's `AssetRegistry`.
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Antigravity => "icons/tabs/antigravity.png",
            Self::Claude => "icons/tabs/claude.png",
            Self::Cursor => "icons/tabs/cursor.png",
            Self::Codex => "icons/tabs/codex.png",
            Self::Gemini => "icons/tabs/gemini.png",
            Self::Copilot => "icons/tabs/copilot.png",
            Self::Aider => "icons/tabs/aider.png",
            Self::OpenCode => "icons/tabs/opencode.png",
            Self::Terminal => "icons/tabs/terminal.png",
            Self::Macros => "icons/tabs/macros.png",
            Self::Rust => "icons/tabs/rust.png",
            Self::Python => "icons/tabs/python.png",
            Self::TypeScript => "icons/tabs/typescript.png",
            Self::JavaScript => "icons/tabs/javascript.png",
            Self::Scheme => "icons/tabs/scheme.png",
            Self::C => "icons/tabs/c.png",
            Self::Cpp => "icons/tabs/cpp.png",
            Self::Go => "icons/tabs/go.png",
            Self::Zig => "icons/tabs/zig.png",
            Self::Java => "icons/tabs/java.png",
            Self::Ruby => "icons/tabs/ruby.png",
            Self::Lua => "icons/tabs/lua.png",
            Self::Html => "icons/tabs/html.png",
            Self::Css => "icons/tabs/css.png",
            Self::Json => "icons/tabs/json.png",
            Self::Config => "icons/tabs/config.png",
            Self::Sql => "icons/tabs/sql.png",
            Self::Markdown => "icons/tabs/markdown.png",
            Self::Org => "icons/tabs/org.png",
            Self::Grid => "icons/tabs/grid.png",
            Self::Hex => "icons/tabs/hex.png",
            Self::Git => "icons/tabs/git.png",
            Self::Folder => "icons/tabs/folder.png",
            Self::Search => "icons/tabs/search.png",
            Self::Web => "icons/tabs/web.png",
            Self::Help => "icons/tabs/help.png",
            Self::Debug => "icons/tabs/debug.png",
            Self::Image => "icons/tabs/image.png",
            Self::Code => "icons/tabs/code.png",
            Self::Text => "icons/tabs/text.png",
            Self::File => "icons/tabs/file.png",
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
}

type ScaledIconCache = HashMap<(TabIcon, u32), Arc<RenderImage>>;

/// Decode a bundled 256×256 PNG tab icon and high-quality downsample it in
/// premultiplied alpha to exact `device_px × device_px` device pixels, cached
/// per `(TabIcon, device_px)`.
///
/// GPUI's GPU image atlas samples textures with single-level bilinear filtering
/// (no mipmaps), so painting a 256×256 PNG directly into a 44×44 Retina rect
/// produces severe minification aliasing. Prescaling once per DPI to exact 1:1
/// device pixels gives razor-sharp, smooth edges with zero GPU aliasing and
/// zero async first-frame flicker.
fn load_scaled_tab_icon(icon: TabIcon, device_px: u32) -> Option<Arc<RenderImage>> {
    let device_px = device_px.clamp(8, 256);
    static CACHE: OnceLock<Mutex<ScaledIconCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(icon, device_px))
    {
        return Some(hit.clone());
    }

    let bytes = crate::assets::Assets
        .load(icon.asset_path())
        .ok()
        .flatten()?;
    let mut rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();

    if rgba.width() != device_px || rgba.height() != device_px {
        // Premultiply RGB by alpha so transparent squircle corners never bleed
        // dark fringes during resampling.
        for p in rgba.pixels_mut() {
            let a = p[3] as u32;
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
        rgba = image::imageops::resize(
            &rgba,
            device_px,
            device_px,
            image::imageops::FilterType::CatmullRom,
        );
        for p in rgba.pixels_mut() {
            let a = p[3] as u32;
            let unpremul = |c: u8| {
                (c as u32 * 255 + a / 2)
                    .checked_div(a)
                    .map_or(0, |v| v.min(255) as u8)
            };
            let (r, g, b) = (unpremul(p[0]), unpremul(p[1]), unpremul(p[2]));
            // Convert straight RGBA -> straight BGRA8 for GPUI's RenderImage.
            p[0] = b;
            p[1] = g;
            p[2] = r;
        }
    } else {
        for p in rgba.pixels_mut() {
            p.0.swap(0, 2);
        }
    }

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    if let Ok(mut guard) = cache.lock() {
        guard.insert((icon, device_px), render_img.clone());
    }
    Some(render_img)
}

/// Render a squircle tab icon as a fixed-size GPUI full-color image element,
/// rasterized at exact 1:1 device pixels for the window's live scale factor.
pub fn render_tab_icon(icon: TabIcon, size_px: f32, dimmed: bool) -> AnyElement {
    let source = ImageSource::Custom(Arc::new(move |window, _cx| {
        let device_px = (size_px * window.scale_factor()).round().max(8.0) as u32;
        load_scaled_tab_icon(icon, device_px).map(Ok)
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

/// Buffer metadata used to choose a [`TabIcon`]. Works uniformly for local
/// documents, remote proxy documents, and remote multiplexer buffer summaries.
#[derive(Debug, Default)]
pub struct TabIconInput<'a> {
    pub name: &'a str,
    pub path: Option<&'a str>,
    pub major_mode: &'a str,
    pub special_mode: Option<&'a str>,
    pub is_terminal: bool,
    pub is_grid: bool,
    pub is_hex: bool,
    pub active_agent: Option<AiAgent>,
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
        "java" | "scala" | "kotlin" => Some(TabIcon::Java),
        "ruby" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "html" | "xml" => Some(TabIcon::Html),
        "css" | "scss" | "sass" => Some(TabIcon::Css),
        "json" | "jsonc" => Some(TabIcon::Json),
        "toml" | "yaml" | "yml" | "ini" | "conf" | "dockerfile" | "makefile" => {
            Some(TabIcon::Config)
        }
        "sql" => Some(TabIcon::Sql),
        "markdown" | "gfm" | "md" => Some(TabIcon::Markdown),
        "bash" | "sh" | "zsh" | "fish" | "powershell" => Some(TabIcon::Terminal),
        "text" => Some(TabIcon::Text),
        "ocaml" | "haskell" | "elixir" | "r" | "swift" | "csharp" | "php" | "dart" | "nix"
        | "perl" | "erlang" | "julia" | "nim" => Some(TabIcon::Code),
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

    // Well-known extensionless filenames & dotfiles.
    match lower_name.as_str() {
        "makefile" | "gnumakefile" | "dockerfile" | "containerfile" | "justfile"
        | "cmakelists.txt" | "cargo.lock" | "flake.lock" | "package-lock.json"
        | "pnpm-lock.yaml" | "yarn.lock" | ".gitignore" | ".gitattributes" | ".gitmodules"
        | ".editorconfig" | ".env" | ".env.local" | "rust-toolchain" => {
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
        "java" | "scala" | "sc" | "sbt" | "kt" | "kts" => Some(TabIcon::Java),
        "rb" | "rake" | "gemspec" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "html" | "htm" | "xhtml" | "xml" | "plist" | "wxs" | "wxi" => Some(TabIcon::Html),
        "css" | "scss" | "sass" | "less" => Some(TabIcon::Css),
        "json" | "jsonc" | "json5" => Some(TabIcon::Json),
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" | "lock" | "properties"
        | "desktop" => Some(TabIcon::Config),
        "sql" | "sqlite" | "db" => Some(TabIcon::Sql),
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" => Some(TabIcon::Markdown),
        "org" => Some(TabIcon::Org),
        "csv" | "tsv" | "tab" | "psv" | "xlsx" | "xls" => Some(TabIcon::Grid),
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "psd1" | "bat" | "cmd" => {
            Some(TabIcon::Terminal)
        }
        "diff" | "patch" => Some(TabIcon::Git),
        "tex" | "sty" | "cls" | "typ" | "rst" | "adoc" => Some(TabIcon::Help),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "icns" | "bmp" | "mmd"
        | "mermaid" => Some(TabIcon::Image),
        "txt" | "text" | "log" => Some(TabIcon::Text),
        "bin" | "wasm" | "o" | "so" | "dylib" | "dll" | "exe" | "a" | "class" => Some(TabIcon::Hex),
        "ml" | "mli" | "hs" | "ex" | "exs" | "r" | "swift" | "cs" | "php" | "dart" | "nix"
        | "v" | "sv" | "nim" | "erl" | "hrl" | "jl" | "pl" | "pm" => Some(TabIcon::Code),
        _ => None,
    }
}

/// Resolve the [`TabIcon`] for a buffer from its live metadata.
pub fn resolve_tab_icon(input: TabIconInput<'_>) -> TabIcon {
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

    // 2. First-class non-text buffer kinds.
    if input.is_grid {
        return TabIcon::Grid;
    }
    if input.is_hex {
        return TabIcon::Hex;
    }

    // 3. Explicit special mode (e.g. magit, dired, help, grep, skim, plot).
    if let Some(special) = input.special_mode
        && let Some(icon) = icon_from_special_or_mode(special)
    {
        return icon;
    }

    let bare_name = normalize_buffer_name(input.name);

    // 4. Special `*...*` buffer names (e.g. *scratch*, *Messages*, *magit*).
    if let Some(icon) = icon_from_special_buffer_name(bare_name) {
        return icon;
    }

    // 5. File path / buffer filename extension.
    if let Some(path) = input.path
        && let Some(icon) = icon_from_filename_or_ext(path)
    {
        return icon;
    }
    if let Some(icon) = icon_from_filename_or_ext(bare_name) {
        return icon;
    }

    // 6. Major mode fallback (e.g. `M-x rust-mode` on an untitled buffer).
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
            let path = icon.asset_path();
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
            let scaled = load_scaled_tab_icon(icon, 44)
                .unwrap_or_else(|| panic!("failed to prescale {path} to 44px"));
            assert_eq!((scaled.size(0).width.0, scaled.size(0).height.0), (44, 44));
        }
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
            TabIcon::Config
        );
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
}
