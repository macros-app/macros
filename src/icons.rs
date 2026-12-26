//! Monochrome icon sets for file types, special buffers, and CLI tools.
//!
//! Bundled 24×24 single-color SVGs live under:
//! - `assets/icons/filetypes/<name>.svg` — languages, markup, config, media, and special buffers
//! - `assets/icons/cli/<name>.svg` — AI agent CLIs (Claude, Antigravity, Codex, Cursor, …),
//!   shells, editors, VCS, runtimes, container/cloud tools, and system monitors
//!
//! GPUI tints monochrome SVGs via the surrounding element's `text_color`, so
//! every icon adapts automatically to light and dark themes.

use std::path::Path;

/// Every bundled filetype icon stem under `assets/icons/filetypes/<stem>.svg`.
#[cfg(test)]
pub const FILETYPE_ICON_NAMES: &[&str] = &[
    "archive",
    "audio",
    "binary",
    "bug",
    "c",
    "clojure",
    "config",
    "cpp",
    "csharp",
    "css",
    "csv",
    "diff",
    "directory",
    "docker",
    "elixir",
    "file",
    "git",
    "globe",
    "go",
    "haskell",
    "help",
    "html",
    "image",
    "java",
    "javascript",
    "json",
    "kotlin",
    "latex",
    "lock",
    "lua",
    "makefile",
    "markdown",
    "mermaid",
    "nix",
    "ocaml",
    "org",
    "pdf",
    "php",
    "powershell",
    "python",
    "r",
    "racket",
    "react",
    "rss",
    "ruby",
    "rust",
    "scala",
    "scheme",
    "scratch",
    "search",
    "shell",
    "sql",
    "swift",
    "text",
    "toml",
    "typescript",
    "typst",
    "video",
    "xml",
    "yaml",
    "zig",
];

/// Every bundled CLI tool icon stem under `assets/icons/cli/<stem>.svg`.
#[cfg(test)]
pub const CLI_ICON_NAMES: &[&str] = &[
    "aider",
    "antigravity",
    "aws",
    "bash",
    "cargo",
    "claude",
    "codex",
    "copilot",
    "curl",
    "cursor",
    "database",
    "debug",
    "docker",
    "fish",
    "gemini",
    "git",
    "github",
    "go",
    "kubernetes",
    "make",
    "monitor",
    "node",
    "opencode",
    "python",
    "ruby",
    "search",
    "ssh",
    "tailscale",
    "terminal",
    "terraform",
    "tmux",
    "vim",
    "zsh",
];

/// Terminal metadata used to pick a live CLI tool icon for a terminal buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalIconContext<'a> {
    pub title: &'a str,
    pub foreground_args: &'a [String],
    pub launched_program: Option<&'a str>,
}

/// Pure-data snapshot of a buffer used to resolve its monochrome header icon.
#[derive(Clone, Copy, Debug)]
pub struct BufferIconContext<'a> {
    pub name: &'a str,
    pub path: Option<&'a Path>,
    pub major_mode: &'a str,
    pub is_grid: bool,
    pub is_hex: bool,
    pub terminal: Option<TerminalIconContext<'a>>,
}

/// Resolve the bundled asset path (`"icons/..."`) for a buffer's header icon.
pub fn buffer_icon_path(ctx: BufferIconContext<'_>) -> &'static str {
    // 1. Live terminal buffer (local or remote): detect running CLI tool / shell.
    if let Some(term) = ctx.terminal {
        return cli_icon_path(term, ctx.name);
    }
    if matches!(ctx.major_mode, "term" | "shell" | "eshell" | "compilation") {
        return cli_icon_path(TerminalIconContext::default(), ctx.name);
    }

    // 2. Specialized buffer views (spreadsheets, hex viewer).
    if ctx.is_grid || ctx.major_mode == "grid" {
        return "icons/filetypes/csv.svg";
    }
    if ctx.is_hex || ctx.major_mode == "hex" {
        return "icons/filetypes/binary.svg";
    }

    // 3. Special non-file buffers (by mode or conventional `*name*`).
    if let Some(icon) = special_buffer_icon(ctx.major_mode, ctx.name) {
        return icon;
    }

    // 4. File path (exact basename, then extension).
    if let Some(path) = ctx.path
        && let Some(icon) = filetype_icon_for_path(path)
    {
        return icon;
    }

    // 5. Buffer name (handles unsaved buffers and remote `host:filename` buffers).
    let stripped = strip_remote_host_prefix(ctx.name);
    if let Some(icon) = filetype_icon_for_name(stripped) {
        return icon;
    }

    // 6. Major mode fallback (e.g. unsaved buffer switched via `M-x rust-mode`).
    if let Some(icon) = filetype_icon_for_mode(ctx.major_mode) {
        return icon;
    }

    "icons/filetypes/file.svg"
}

/// Strip a multiplexer `host:` prefix from a remote buffer name (e.g.
/// `"box:main.rs"` -> `"main.rs"`), leaving Windows drive paths (`C:\...`) intact.
fn strip_remote_host_prefix(name: &str) -> &str {
    if let Some((prefix, rest)) = name.split_once(':')
        && prefix.len() > 1
        && !prefix.contains('/')
        && !prefix.contains('\\')
        && !rest.is_empty()
    {
        return rest;
    }
    name
}

/// Strip Emacs uniquify suffixes such as `"<2>"` or `"<dir>"` from a buffer name.
fn strip_uniquify_suffix(name: &str) -> &str {
    if let Some(idx) = name.rfind('<')
        && name.ends_with('>')
        && idx > 0
    {
        return &name[..idx];
    }
    name
}

/// Icon for Emacs/Macros special buffers (dired, magit, grep, help, feeds, etc.).
fn special_buffer_icon(major_mode: &str, buffer_name: &str) -> Option<&'static str> {
    let mode = major_mode.to_ascii_lowercase();
    let base = strip_remote_host_prefix(buffer_name);
    let lower_name = base.to_ascii_lowercase();

    match mode.as_str() {
        "dired" | "dired-sidebar" | "wdired" | "ibuffer" => {
            return Some("icons/filetypes/directory.svg");
        }
        "magit" | "magit-status" | "magit-log" | "magit-diff" | "magit-blame" | "magit-commit"
        | "magit-refs" | "magit-stash" => {
            return Some("icons/filetypes/git.svg");
        }
        "ediff" | "diff" => return Some("icons/filetypes/diff.svg"),
        "grep" | "occur" | "rg" | "results" => return Some("icons/filetypes/search.svg"),
        "help" | "tutorial" | "welcome" | "info" => return Some("icons/filetypes/help.svg"),
        "feeds" | "feeds-entry" => return Some("icons/filetypes/rss.svg"),
        "skim" => return Some("icons/filetypes/globe.svg"),
        "dap" | "dap-ui" | "dap-repl" => return Some("icons/filetypes/bug.svg"),
        "anvil" | "repl" => return Some("icons/filetypes/scratch.svg"),
        "org-agenda" => return Some("icons/filetypes/org.svg"),
        _ => {}
    }

    if lower_name.starts_with("*magit") {
        return Some("icons/filetypes/git.svg");
    }
    if lower_name.starts_with("*dired") || lower_name.starts_with("*files") {
        return Some("icons/filetypes/directory.svg");
    }
    if lower_name.starts_with("*grep") || lower_name.starts_with("*occur") {
        return Some("icons/filetypes/search.svg");
    }
    if lower_name.starts_with("*help")
        || lower_name.starts_with("*welcome")
        || lower_name.starts_with("*tutorial")
    {
        return Some("icons/filetypes/help.svg");
    }
    if lower_name.starts_with("*feeds") {
        return Some("icons/filetypes/rss.svg");
    }
    if lower_name.starts_with("*skim") {
        return Some("icons/filetypes/globe.svg");
    }
    if lower_name.starts_with("*dap") {
        return Some("icons/filetypes/bug.svg");
    }
    if lower_name.starts_with("*ediff") || lower_name.starts_with("*diff") {
        return Some("icons/filetypes/diff.svg");
    }
    if lower_name.starts_with("*scratch")
        || lower_name.starts_with("*messages")
        || lower_name.starts_with("*anvil")
    {
        return Some("icons/filetypes/scratch.svg");
    }
    if lower_name.starts_with("*terminal")
        || lower_name.starts_with("*shell")
        || lower_name.starts_with("*compilation")
    {
        return Some("icons/cli/terminal.svg");
    }
    None
}

/// Resolve a file path to a monochrome filetype icon asset path.
pub fn filetype_icon_for_path(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    filetype_icon_for_name(name)
}

/// Resolve a file basename (exact filename or extension) to a filetype icon path.
pub fn filetype_icon_for_name(raw_name: &str) -> Option<&'static str> {
    let clean = strip_uniquify_suffix(raw_name);
    let basename = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    let lower = basename.to_ascii_lowercase();

    // Exact well-known filenames first.
    match lower.as_str() {
        "dockerfile"
        | "containerfile"
        | ".dockerignore"
        | "docker-compose.yml"
        | "docker-compose.yaml"
        | "compose.yml"
        | "compose.yaml" => {
            return Some("icons/filetypes/docker.svg");
        }
        "makefile" | "gnumakefile" | "cmakelists.txt" | "justfile" | "meson.build"
        | "build.bazel" | "workspace" | "rakefile" => {
            return Some("icons/filetypes/makefile.svg");
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | "commit_editmsg"
        | "git-rebase-todo" => {
            return Some("icons/filetypes/git.svg");
        }
        "cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "bun.lock"
        | "bun.lockb" | "flake.lock" | "poetry.lock" | "uv.lock" | "gemfile.lock" => {
            return Some("icons/filetypes/lock.svg");
        }
        "dune" | "dune-project" | "dune-workspace" => {
            return Some("icons/filetypes/scheme.svg");
        }
        "gemfile" => return Some("icons/filetypes/ruby.svg"),
        ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" | ".zshenv" | ".profile" => {
            return Some("icons/filetypes/shell.svg");
        }
        ".env" | ".env.local" | ".env.example" | ".editorconfig" | ".prettierrc" | ".eslintrc"
        | ".npmrc" | ".rustfmt.toml" => {
            return Some("icons/filetypes/config.svg");
        }
        "license" | "notice" | "copying" | "authors" | "changelog" => {
            return Some("icons/filetypes/text.svg");
        }
        _ => {}
    }

    if lower.starts_with("dockerfile.") {
        return Some("icons/filetypes/docker.svg");
    }
    if lower.starts_with(".env.") {
        return Some("icons/filetypes/config.svg");
    }

    let ext = basename.rsplit_once('.')?.1.to_ascii_lowercase();
    filetype_icon_for_extension(&ext)
}

/// Resolve a lower-case file extension (no leading dot) to a filetype icon path.
pub fn filetype_icon_for_extension(ext: &str) -> Option<&'static str> {
    let icon = match ext {
        // Systems & compiled
        "rs" => "icons/filetypes/rust.svg",
        "c" | "h" => "icons/filetypes/c.svg",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ipp" | "tpp" => "icons/filetypes/cpp.svg",
        "go" | "mod" | "sum" => "icons/filetypes/go.svg",
        "zig" | "zon" => "icons/filetypes/zig.svg",
        "swift" => "icons/filetypes/swift.svg",
        "cs" | "csx" => "icons/filetypes/csharp.svg",

        // Lisps
        "scm" | "ss" | "sld" | "sls" | "steel" | "el" | "lisp" | "lsp" | "cl" => {
            "icons/filetypes/scheme.svg"
        }
        "rkt" => "icons/filetypes/racket.svg",
        "clj" | "cljs" | "cljc" | "edn" => "icons/filetypes/clojure.svg",

        // JVM, scripting & dynamic
        "java" => "icons/filetypes/java.svg",
        "kt" | "kts" => "icons/filetypes/kotlin.svg",
        "scala" | "sc" | "sbt" => "icons/filetypes/scala.svg",
        "py" | "pyi" | "pyw" => "icons/filetypes/python.svg",
        "rb" | "gemspec" | "rake" => "icons/filetypes/ruby.svg",
        "lua" => "icons/filetypes/lua.svg",
        "r" | "rmd" => "icons/filetypes/r.svg",
        "php" | "phtml" => "icons/filetypes/php.svg",
        "sh" | "bash" | "zsh" | "fish" | "ksh" => "icons/filetypes/shell.svg",
        "ps1" | "psm1" | "psd1" => "icons/filetypes/powershell.svg",

        // Web
        "js" | "mjs" | "cjs" => "icons/filetypes/javascript.svg",
        "ts" | "mts" | "cts" => "icons/filetypes/typescript.svg",
        "jsx" | "tsx" => "icons/filetypes/react.svg",
        "html" | "htm" | "xhtml" => "icons/filetypes/html.svg",
        "css" | "scss" | "sass" | "less" => "icons/filetypes/css.svg",
        "json" | "jsonc" | "jsonl" | "ndjson" => "icons/filetypes/json.svg",

        // Functional & declarative
        "ml" | "mli" | "mll" | "mly" => "icons/filetypes/ocaml.svg",
        "hs" | "lhs" | "cabal" => "icons/filetypes/haskell.svg",
        "ex" | "exs" | "heex" => "icons/filetypes/elixir.svg",
        "nix" => "icons/filetypes/nix.svg",

        // Markup, notes & diagrams
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" => "icons/filetypes/markdown.svg",
        "org" => "icons/filetypes/org.svg",
        "tex" | "sty" | "cls" | "bib" => "icons/filetypes/latex.svg",
        "typ" => "icons/filetypes/typst.svg",
        "mmd" | "mermaid" => "icons/filetypes/mermaid.svg",
        "txt" | "text" | "log" | "rst" | "adoc" => "icons/filetypes/text.svg",

        // Data, spreadsheets & config
        "csv" | "tsv" | "tab" | "psv" | "xlsx" | "xls" | "ods" => "icons/filetypes/csv.svg",
        "yaml" | "yml" => "icons/filetypes/yaml.svg",
        "toml" => "icons/filetypes/toml.svg",
        "xml" | "plist" | "wxs" | "wxi" | "xaml" | "xsd" | "xsl" => "icons/filetypes/xml.svg",
        "sql" | "sqlite" | "sqlite3" | "db" => "icons/filetypes/sql.svg",
        "ini" | "conf" | "cfg" | "env" | "properties" | "desktop" => "icons/filetypes/config.svg",
        "lock" => "icons/filetypes/lock.svg",
        "diff" | "patch" => "icons/filetypes/diff.svg",
        "mk" | "cmake" => "icons/filetypes/makefile.svg",

        // Media, docs, archives, binaries
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "bmp" | "tiff" | "tif"
        | "avif" => "icons/filetypes/image.svg",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => "icons/filetypes/audio.svg",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => "icons/filetypes/video.svg",
        "pdf" => "icons/filetypes/pdf.svg",
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "zst" | "rar" | "dmg" => {
            "icons/filetypes/archive.svg"
        }
        "bin" | "wasm" | "o" | "a" | "so" | "dylib" | "dll" | "exe" | "elf" | "class" => {
            "icons/filetypes/binary.svg"
        }
        _ => return None,
    };
    Some(icon)
}

/// Map a major mode name (e.g. `"rust"`, `"steel"`, `"org"`) to a filetype icon path.
pub fn filetype_icon_for_mode(major_mode: &str) -> Option<&'static str> {
    let icon = match major_mode.to_ascii_lowercase().as_str() {
        "rust" => "icons/filetypes/rust.svg",
        "python" => "icons/filetypes/python.svg",
        "javascript" => "icons/filetypes/javascript.svg",
        "typescript" => "icons/filetypes/typescript.svg",
        "tsx" | "jsx" => "icons/filetypes/react.svg",
        "scheme" | "steel" | "macros-steel" | "lisp" => "icons/filetypes/scheme.svg",
        "racket" => "icons/filetypes/racket.svg",
        "clojure" => "icons/filetypes/clojure.svg",
        "c" => "icons/filetypes/c.svg",
        "cpp" | "c++" => "icons/filetypes/cpp.svg",
        "go" => "icons/filetypes/go.svg",
        "zig" => "icons/filetypes/zig.svg",
        "java" => "icons/filetypes/java.svg",
        "scala" => "icons/filetypes/scala.svg",
        "ruby" => "icons/filetypes/ruby.svg",
        "lua" => "icons/filetypes/lua.svg",
        "r" => "icons/filetypes/r.svg",
        "ocaml" => "icons/filetypes/ocaml.svg",
        "haskell" => "icons/filetypes/haskell.svg",
        "elixir" => "icons/filetypes/elixir.svg",
        "bash" | "sh" | "zsh" => "icons/filetypes/shell.svg",
        "powershell" => "icons/filetypes/powershell.svg",
        "html" => "icons/filetypes/html.svg",
        "css" => "icons/filetypes/css.svg",
        "json" => "icons/filetypes/json.svg",
        "yaml" => "icons/filetypes/yaml.svg",
        "toml" => "icons/filetypes/toml.svg",
        "sql" => "icons/filetypes/sql.svg",
        "markdown" => "icons/filetypes/markdown.svg",
        "org" | "org-agenda" => "icons/filetypes/org.svg",
        "latex" => "icons/filetypes/latex.svg",
        "typst" => "icons/filetypes/typst.svg",
        "mermaid" => "icons/filetypes/mermaid.svg",
        "swift" => "icons/filetypes/swift.svg",
        "kotlin" => "icons/filetypes/kotlin.svg",
        "csharp" => "icons/filetypes/csharp.svg",
        "php" => "icons/filetypes/php.svg",
        "nix" => "icons/filetypes/nix.svg",
        "xml" => "icons/filetypes/xml.svg",
        "grid" => "icons/filetypes/csv.svg",
        "hex" => "icons/filetypes/binary.svg",
        _ => return None,
    };
    Some(icon)
}

/// Classification tier for a detected CLI icon so foreground tools outrank
/// wrapper shells/sessions (e.g. `claude` inside `ssh` or `zsh`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliTier {
    /// Interactive app or specialized CLI tool (`claude`, `agy`, `codex`, `cursor`, `vim`, …).
    Tool(&'static str),
    /// Session wrapper that may host another CLI inside it (`ssh`, `tmux`, …).
    Wrapper(&'static str),
    /// Interactive login shell (`zsh`, `bash`, `fish`).
    Shell(&'static str),
}

impl CliTier {
    fn path(self) -> &'static str {
        match self {
            CliTier::Tool(p) | CliTier::Wrapper(p) | CliTier::Shell(p) => p,
        }
    }
}

/// Resolve the monochrome CLI tool icon for a terminal buffer.
pub fn cli_icon_path(term: TerminalIconContext<'_>, buffer_name: &str) -> &'static str {
    let fg = cli_tier_from_args(term.foreground_args);
    let launched = term
        .launched_program
        .filter(|s| !s.is_empty())
        .and_then(cli_tier_from_token);

    // 1. Live foreground process is a concrete CLI tool (highest signal).
    if let Some(CliTier::Tool(path)) = fg {
        return path;
    }

    // 2. Terminal was launched directly for a specific CLI tool (`M-x term-run claude`).
    if let Some(CliTier::Tool(path)) = launched {
        return path;
    }

    // 3. Terminal OSC title identifies an active CLI tool (handles remote
    //    multiplexed terminals, SSH/tmux inner tools, and Windows ConPTY).
    if let Some(CliTier::Tool(path)) = cli_tier_from_title(term.title) {
        return path;
    }

    // 4. Session wrapper (`ssh`, `tmux`, `zellij`) from foreground process or launch.
    if let Some(CliTier::Wrapper(path)) = fg.or(launched) {
        return path;
    }

    // 5. Interactive shell (`zsh`, `bash`, `fish`) from foreground process or launch.
    if let Some(tier) = fg.or(launched) {
        return tier.path();
    }

    // 6. Wrapper or shell hinted in the OSC title.
    if let Some(tier) = cli_tier_from_title(term.title) {
        return tier.path();
    }

    // 7. Buffer name hint (e.g. `*claude*`, `*antigravity*`, `*codex*`, `*cursor*`).
    let clean_buf = strip_uniquify_suffix(strip_remote_host_prefix(buffer_name))
        .trim_matches(|c: char| c == '*' || c.is_whitespace());
    if let Some(tier) = cli_tier_from_token(clean_buf) {
        return tier.path();
    }

    "icons/cli/terminal.svg"
}

/// Normalize a single command token or path into its lowercase executable stem
/// (stripping directories, login-shell leading `-`, and `.exe`/`.cmd`/`.js`/`.mjs` suffixes).
fn normalize_cli_token(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let base = base.trim_start_matches('-');
    let lower = base.to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".mjs", ".cjs", ".js", ".py", ".sh"] {
        if let Some(stripped) = lower.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_string();
        }
    }
    lower
}

/// Classify a single executable name or path token into its CLI icon tier.
fn cli_tier_from_token(raw: &str) -> Option<CliTier> {
    let stem = normalize_cli_token(raw);
    let lower_full = raw.to_ascii_lowercase();

    // Check full path substrings for scoped/bundled CLI binaries (e.g.
    // `@anthropic-ai/claude-code`, `@openai/codex`, `antigravity-cli`, `cursor-agent`).
    if lower_full.contains("claude-code") || lower_full.contains("@anthropic") {
        return Some(CliTier::Tool("icons/cli/claude.svg"));
    }
    if lower_full.contains("antigravity") {
        return Some(CliTier::Tool("icons/cli/antigravity.svg"));
    }
    if lower_full.contains("@openai/codex") || lower_full.contains("openai-codex") {
        return Some(CliTier::Tool("icons/cli/codex.svg"));
    }
    if lower_full.contains("cursor-agent") || lower_full.contains("cursor.app") {
        return Some(CliTier::Tool("icons/cli/cursor.svg"));
    }

    match stem.as_str() {
        // AI & coding agent CLIs
        "claude" | "claude-code" => Some(CliTier::Tool("icons/cli/claude.svg")),
        "agy" | "antigravity" | "antigravity-cli" => {
            Some(CliTier::Tool("icons/cli/antigravity.svg"))
        }
        "codex" | "codex-cli" => Some(CliTier::Tool("icons/cli/codex.svg")),
        "cursor" | "cursor-agent" | "cursor-cli" => Some(CliTier::Tool("icons/cli/cursor.svg")),
        "gemini" | "gemini-cli" => Some(CliTier::Tool("icons/cli/gemini.svg")),
        "copilot" | "github-copilot-cli" => Some(CliTier::Tool("icons/cli/copilot.svg")),
        "aider" | "aider-chat" => Some(CliTier::Tool("icons/cli/aider.svg")),
        "opencode" => Some(CliTier::Tool("icons/cli/opencode.svg")),

        // Editors
        "vim" | "vi" | "nvim" | "neovim" | "hx" | "helix" | "nano" | "emacs" | "kak" => {
            Some(CliTier::Tool("icons/cli/vim.svg"))
        }

        // Version control & forges
        "git" | "lazygit" | "tig" | "gitui" | "jj" | "delta" => {
            Some(CliTier::Tool("icons/cli/git.svg"))
        }
        "gh" => Some(CliTier::Tool("icons/cli/github.svg")),

        // Languages, runtimes & build tools
        "cargo" | "rustc" | "rustup" | "rust-analyzer" | "clippy-driver" => {
            Some(CliTier::Tool("icons/cli/cargo.svg"))
        }
        "node" | "nodejs" | "npm" | "npx" | "yarn" | "pnpm" | "pnpx" | "bun" | "bunx" | "deno" => {
            Some(CliTier::Tool("icons/cli/node.svg"))
        }
        "python" | "python3" | "ipython" | "pip" | "pip3" | "uv" | "uvx" | "pytest" | "poetry"
        | "ruff" | "mypy" => Some(CliTier::Tool("icons/cli/python.svg")),
        "go" | "gofmt" | "gopls" => Some(CliTier::Tool("icons/cli/go.svg")),
        "ruby" | "irb" | "bundle" | "bundler" | "rails" | "gem" | "rake" => {
            Some(CliTier::Tool("icons/cli/ruby.svg"))
        }
        "make" | "gmake" | "cmake" | "just" | "ninja" | "bazel" | "meson" => {
            Some(CliTier::Tool("icons/cli/make.svg"))
        }

        // Containers, cloud & infra
        "docker" | "podman" | "colima" | "lazydocker" | "orb" => {
            Some(CliTier::Tool("icons/cli/docker.svg"))
        }
        "kubectl" | "k9s" | "helm" | "minikube" | "kind" | "kubectx" | "kubens" => {
            Some(CliTier::Tool("icons/cli/kubernetes.svg"))
        }
        "terraform" | "tofu" | "opentofu" | "pulumi" => {
            Some(CliTier::Tool("icons/cli/terraform.svg"))
        }
        "aws" | "gcloud" | "gsutil" | "az" | "fly" | "flyctl" | "wrangler" | "vercel" => {
            Some(CliTier::Tool("icons/cli/aws.svg"))
        }

        // Networking
        "tailscale" => Some(CliTier::Tool("icons/cli/tailscale.svg")),
        "curl" | "wget" | "http" | "https" | "xh" | "grpcurl" => {
            Some(CliTier::Tool("icons/cli/curl.svg"))
        }

        // System monitors, databases, search & debuggers
        "htop" | "btop" | "top" | "bpytop" | "glances" | "nvtop" | "btm" | "bottom" => {
            Some(CliTier::Tool("icons/cli/monitor.svg"))
        }
        "psql" | "sqlite3" | "mysql" | "mariadb" | "mongosh" | "redis-cli" | "duckdb" | "pgcli"
        | "mycli" => Some(CliTier::Tool("icons/cli/database.svg")),
        "rg" | "ripgrep" | "fzf" | "fd" | "fdfind" | "ag" | "grep" | "jq" | "yq" => {
            Some(CliTier::Tool("icons/cli/search.svg"))
        }
        "gdb" | "lldb" | "dlv" | "strace" | "dtrace" => Some(CliTier::Tool("icons/cli/debug.svg")),

        // Session wrappers (lower priority than an inner tool reported in OSC title)
        "ssh" | "mosh" | "mosh-client" | "scp" | "sftp" | "rsync" => {
            Some(CliTier::Wrapper("icons/cli/ssh.svg"))
        }
        "tmux" | "screen" | "zellij" => Some(CliTier::Wrapper("icons/cli/tmux.svg")),

        // Interactive shells
        "zsh" => Some(CliTier::Shell("icons/cli/zsh.svg")),
        "bash" => Some(CliTier::Shell("icons/cli/bash.svg")),
        "fish" => Some(CliTier::Shell("icons/cli/fish.svg")),
        "sh" | "dash" | "ash" | "ksh" | "tcsh" | "csh" | "nu" | "pwsh" | "powershell" => {
            Some(CliTier::Shell("icons/cli/terminal.svg"))
        }
        _ => None,
    }
}

/// Inspect a process's leading argv tokens (e.g. `["node", "/opt/homebrew/bin/claude"]`),
/// unwrapping common runtime/launcher wrappers (`node`, `bun`, `python3`, `npx`, `uvx`, `env`, `gh`)
/// so script-hosted CLIs resolve to their actual tool icon.
fn cli_tier_from_args(args: &[String]) -> Option<CliTier> {
    let first = args.first()?;
    let stem = normalize_cli_token(first);

    // Special subcommand: `gh copilot ...`
    if stem == "gh"
        && args
            .get(1)
            .is_some_and(|a| a.eq_ignore_ascii_case("copilot"))
    {
        return Some(CliTier::Tool("icons/cli/copilot.svg"));
    }

    // For runtime/command launchers, inspect subsequent non-flag tokens first so
    // `node /path/to/claude`, `npx @openai/codex`, `python3 -m aider`, `sudo nvim`,
    // `env claude`, etc. resolve to the hosted CLI tool rather than the runtime.
    let is_wrapper = matches!(
        stem.as_str(),
        "node"
            | "nodejs"
            | "bun"
            | "bunx"
            | "deno"
            | "npx"
            | "pnpx"
            | "npm"
            | "pnpm"
            | "yarn"
            | "python"
            | "python3"
            | "uv"
            | "uvx"
            | "ruby"
            | "bundle"
            | "env"
            | "sudo"
            | "doas"
            | "time"
            | "caffeinate"
            | "rlwrap"
            | "exec"
    );

    if is_wrapper {
        for arg in args.iter().skip(1) {
            if arg.starts_with('-') || arg.contains('=') {
                continue;
            }
            if let Some(inner @ CliTier::Tool(_)) = cli_tier_from_token(arg) {
                return Some(inner);
            }
            // Don't keep scanning arbitrary user arguments after a wrapper's
            // target command unless we're skipping a subcommand like `run`/`exec`/`-m`.
            let lower = arg.to_ascii_lowercase();
            if !matches!(lower.as_str(), "run" | "exec" | "dlx" | "x" | "tool") {
                break;
            }
        }
    }

    cli_tier_from_token(first)
}

/// Inspect a terminal OSC window title for an active CLI tool.
fn cli_tier_from_title(raw_title: &str) -> Option<CliTier> {
    let title = raw_title.trim();
    if title.is_empty() {
        return None;
    }

    let lower = title.to_ascii_lowercase();

    // Unambiguous branded multi-word / product titles (commonly emitted by TUI
    // agents such as `✳ Claude Code`, `Antigravity`, `OpenAI Codex`, `Cursor Agent`).
    if lower.contains("claude code") {
        return Some(CliTier::Tool("icons/cli/claude.svg"));
    }
    if lower.contains("antigravity") {
        return Some(CliTier::Tool("icons/cli/antigravity.svg"));
    }
    if lower.contains("openai codex") || lower.contains("codex cli") {
        return Some(CliTier::Tool("icons/cli/codex.svg"));
    }
    if lower.contains("cursor agent") || lower.contains("cursor cli") {
        return Some(CliTier::Tool("icons/cli/cursor.svg"));
    }
    if lower.contains("github copilot") {
        return Some(CliTier::Tool("icons/cli/copilot.svg"));
    }
    if lower.contains("gemini cli") {
        return Some(CliTier::Tool("icons/cli/gemini.svg"));
    }

    // Strip leading non-alphanumeric spinner/status glyphs (e.g. `✳ `, `⠂ `, `● `)
    // and check the leading command word. Avoid matching bare paths like `~/go`.
    let cleaned = title.trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/');
    let first_word = cleaned.split_whitespace().next().unwrap_or("");
    if first_word.is_empty() || first_word.contains(':') && !first_word.starts_with('/') {
        return None;
    }
    // Reject obvious directory paths (e.g. `~/repos/claude` or `/Users/.../go`).
    if first_word.starts_with('~') || (first_word.starts_with('/') && !first_word.contains("/bin/"))
    {
        return None;
    }

    cli_tier_from_token(first_word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::Assets;
    use gpui::AssetSource;

    #[test]
    fn all_registered_icons_exist_and_are_valid_monochrome_svgs() {
        for name in FILETYPE_ICON_NAMES {
            let path = format!("icons/filetypes/{name}.svg");
            let bytes = Assets
                .load(&path)
                .unwrap()
                .unwrap_or_else(|| panic!("missing bundled icon: {path}"));
            let text = std::str::from_utf8(&bytes).expect("SVG must be valid UTF-8");
            assert!(text.starts_with("<svg "), "{path} missing <svg root");
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{path} viewBox");
            assert!(!text.contains("<text"), "{path} must not use <text> tags");
        }
        for name in CLI_ICON_NAMES {
            let path = format!("icons/cli/{name}.svg");
            let bytes = Assets
                .load(&path)
                .unwrap()
                .unwrap_or_else(|| panic!("missing bundled icon: {path}"));
            let text = std::str::from_utf8(&bytes).expect("SVG must be valid UTF-8");
            assert!(text.starts_with("<svg "), "{path} missing <svg root");
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{path} viewBox");
            assert!(!text.contains("<text"), "{path} must not use <text> tags");
        }
    }

    #[test]
    fn every_bundled_language_and_registered_extension_maps_to_a_specific_icon() {
        for &lang in highlights::BUNDLED_LANGUAGES {
            let icon = filetype_icon_for_mode(lang)
                .unwrap_or_else(|| panic!("bundled language `{lang}` has no filetype icon"));
            assert_ne!(icon, "icons/filetypes/file.svg");
            assert!(Assets.load(icon).unwrap().is_some(), "missing {icon}");
        }
        let file_types = include_str!("../assets/file-types.txt");
        for line in file_types.lines() {
            let ext = line.trim();
            if ext.is_empty() || ext.starts_with('#') {
                continue;
            }
            let icon = filetype_icon_for_extension(ext)
                .unwrap_or_else(|| panic!("extension `.{ext}` from file-types.txt has no icon"));
            assert_ne!(icon, "icons/filetypes/file.svg");
            assert!(Assets.load(icon).unwrap().is_some(), "missing {icon}");
        }
    }

    #[test]
    fn resolves_ai_agent_and_common_cli_tools_from_argv_and_title() {
        let term_with_args = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            cli_icon_path(
                TerminalIconContext {
                    title: "",
                    foreground_args: &owned,
                    launched_program: None,
                },
                "*terminal*",
            )
        };

        // Direct and runtime-wrapped AI agent CLIs
        assert_eq!(term_with_args(&["claude"]), "icons/cli/claude.svg");
        assert_eq!(
            term_with_args(&["node", "/opt/homebrew/bin/claude", "--resume"]),
            "icons/cli/claude.svg"
        );
        assert_eq!(term_with_args(&["agy"]), "icons/cli/antigravity.svg");
        assert_eq!(
            term_with_args(&["node", "/Users/dev/.local/antigravity-cli/index.js"]),
            "icons/cli/antigravity.svg"
        );
        assert_eq!(term_with_args(&["codex"]), "icons/cli/codex.svg");
        assert_eq!(
            term_with_args(&["npx", "@openai/codex"]),
            "icons/cli/codex.svg"
        );
        assert_eq!(term_with_args(&["cursor"]), "icons/cli/cursor.svg");
        assert_eq!(term_with_args(&["cursor-agent"]), "icons/cli/cursor.svg");
        assert_eq!(term_with_args(&["gemini"]), "icons/cli/gemini.svg");
        assert_eq!(term_with_args(&["gh", "copilot"]), "icons/cli/copilot.svg");
        assert_eq!(
            term_with_args(&["python3", "-m", "aider"]),
            "icons/cli/aider.svg"
        );
        assert_eq!(term_with_args(&["opencode"]), "icons/cli/opencode.svg");

        // Common CLI tools and shells
        assert_eq!(term_with_args(&["nvim", "main.rs"]), "icons/cli/vim.svg");
        assert_eq!(term_with_args(&["lazygit"]), "icons/cli/git.svg");
        assert_eq!(term_with_args(&["cargo", "test"]), "icons/cli/cargo.svg");
        assert_eq!(term_with_args(&["docker", "ps"]), "icons/cli/docker.svg");
        assert_eq!(
            term_with_args(&["kubectl", "get", "pods"]),
            "icons/cli/kubernetes.svg"
        );
        assert_eq!(
            term_with_args(&["tailscale", "status"]),
            "icons/cli/tailscale.svg"
        );
        assert_eq!(term_with_args(&["htop"]), "icons/cli/monitor.svg");
        assert_eq!(term_with_args(&["psql"]), "icons/cli/database.svg");
        assert_eq!(term_with_args(&["-zsh"]), "icons/cli/zsh.svg");
        assert_eq!(term_with_args(&["-bash"]), "icons/cli/bash.svg");
        assert_eq!(term_with_args(&["fish"]), "icons/cli/fish.svg");

        // OSC title overrides SSH wrapper when running Claude remotely
        let ssh_args = vec!["ssh".to_string(), "devbox".to_string()];
        assert_eq!(
            cli_icon_path(
                TerminalIconContext {
                    title: "✳ Claude Code",
                    foreground_args: &ssh_args,
                    launched_program: None,
                },
                "*terminal*"
            ),
            "icons/cli/claude.svg"
        );
        assert_eq!(
            cli_icon_path(
                TerminalIconContext {
                    title: "kyle@devbox: ~/repos/macros",
                    foreground_args: &ssh_args,
                    launched_program: None,
                },
                "*terminal*"
            ),
            "icons/cli/ssh.svg"
        );
        // Remote terminal (no local foreground_args) detects tool from OSC title
        assert_eq!(
            cli_icon_path(
                TerminalIconContext {
                    title: "Antigravity — macros",
                    foreground_args: &[],
                    launched_program: None,
                },
                "box:*terminal*"
            ),
            "icons/cli/antigravity.svg"
        );
    }

    #[test]
    fn resolves_filenames_remote_buffers_and_special_buffers() {
        assert_eq!(
            buffer_icon_path(BufferIconContext {
                name: "box:main.rs",
                path: None,
                major_mode: "fundamental",
                is_grid: false,
                is_hex: false,
                terminal: None,
            }),
            "icons/filetypes/rust.svg"
        );
        assert_eq!(
            buffer_icon_path(BufferIconContext {
                name: "Dockerfile",
                path: Some(Path::new("/app/Dockerfile")),
                major_mode: "fundamental",
                is_grid: false,
                is_hex: false,
                terminal: None,
            }),
            "icons/filetypes/docker.svg"
        );
        assert_eq!(
            buffer_icon_path(BufferIconContext {
                name: "*magit: macros*",
                path: None,
                major_mode: "magit-status",
                is_grid: false,
                is_hex: false,
                terminal: None,
            }),
            "icons/filetypes/git.svg"
        );
        assert_eq!(
            buffer_icon_path(BufferIconContext {
                name: "sales.csv",
                path: Some(Path::new("sales.csv")),
                major_mode: "grid",
                is_grid: true,
                is_hex: false,
                terminal: None,
            }),
            "icons/filetypes/csv.svg"
        );
    }
}
