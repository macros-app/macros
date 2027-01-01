//! Built-in language server catalog, PATH detection, and `(lsp-language …)`
//! configuration helpers for the Settings window's Languages & LSP tab.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::gui_settings::SavedLspConfig;
use crate::script::steel_quote;

/// One language entry shown in the Settings → Languages & LSP catalog.
#[derive(Debug, Clone, Copy)]
pub struct LspLanguageSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub extensions: &'static [&'static str],
    pub language_ids: &'static [(&'static str, &'static str)],
    pub default_command: &'static str,
    pub install_hint: &'static str,
    pub builtin: bool,
    pub default_format_on_save: bool,
    pub default_inlay_hints: bool,
}

/// Curated catalog of common language servers matching `scheme/lsp.scm` and
/// popular Macros languages. External servers remain opt-in until enabled in
/// Settings or `init.scm`.
pub const CATALOG: &[LspLanguageSpec] = &[
    LspLanguageSpec {
        id: "rust",
        label: "Rust",
        extensions: &["rs"],
        language_ids: &[],
        default_command: "rust-analyzer",
        install_hint: "rustup component add rust-analyzer",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "go",
        label: "Go",
        extensions: &["go"],
        language_ids: &[],
        default_command: "gopls",
        install_hint: "go install golang.org/x/tools/gopls@latest",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "typescript",
        label: "TypeScript",
        extensions: &["ts", "tsx"],
        language_ids: &[("ts", "typescript"), ("tsx", "typescriptreact")],
        default_command: "typescript-language-server --stdio",
        install_hint: "npm install -g typescript-language-server typescript",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "javascript",
        label: "JavaScript",
        extensions: &["js", "jsx"],
        language_ids: &[("js", "javascript"), ("jsx", "javascriptreact")],
        default_command: "typescript-language-server --stdio",
        install_hint: "npm install -g typescript-language-server typescript",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "python",
        label: "Python",
        extensions: &["py"],
        language_ids: &[],
        default_command: "pylsp",
        install_hint: "pip install python-lsp-server (or set command to pyright-langserver --stdio)",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "c",
        label: "C",
        extensions: &["c", "h"],
        language_ids: &[],
        default_command: "clangd",
        install_hint: "Install LLVM / clangd (e.g. brew install llvm)",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "cpp",
        label: "C++",
        extensions: &["cpp", "cc", "cxx", "hpp", "hh"],
        language_ids: &[],
        default_command: "clangd",
        install_hint: "Install LLVM / clangd (e.g. brew install llvm)",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "zig",
        label: "Zig",
        extensions: &["zig"],
        language_ids: &[],
        default_command: "zls",
        install_hint: "Install zls (e.g. brew install zls)",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "lua",
        label: "Lua",
        extensions: &["lua"],
        language_ids: &[],
        default_command: "lua-language-server",
        install_hint: "brew install lua-language-server",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "ocaml",
        label: "OCaml",
        extensions: &["ml", "mli"],
        language_ids: &[],
        default_command: "ocamllsp",
        install_hint: "opam install ocaml-lsp-server",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "ruby",
        label: "Ruby",
        extensions: &["rb"],
        language_ids: &[],
        default_command: "solargraph stdio",
        install_hint: "gem install solargraph",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "scala",
        label: "Scala",
        extensions: &["scala", "sc", "sbt"],
        language_ids: &[],
        default_command: "metals",
        install_hint: "cs install metals",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "clojure",
        label: "Clojure",
        extensions: &["clj", "cljs", "cljc", "edn"],
        language_ids: &[],
        default_command: "clojure-lsp",
        install_hint: "brew install clojure-lsp/brew/clojure-lsp-native",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "elixir",
        label: "Elixir",
        extensions: &["ex", "exs"],
        language_ids: &[],
        default_command: "elixir-ls",
        install_hint: "brew install elixir-ls",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "haskell",
        label: "Haskell",
        extensions: &["hs"],
        language_ids: &[],
        default_command: "haskell-language-server-wrapper --lsp",
        install_hint: "ghcup install hls",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "java",
        label: "Java",
        extensions: &["java"],
        language_ids: &[],
        default_command: "jdtls",
        install_hint: "brew install jdtls",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "swift",
        label: "Swift",
        extensions: &["swift"],
        language_ids: &[],
        default_command: "sourcekit-lsp",
        install_hint: "Included with Xcode / Swift toolchain",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "csharp",
        label: "C#",
        extensions: &["cs"],
        language_ids: &[],
        default_command: "csharp-ls",
        install_hint: "dotnet tool install --global csharp-ls",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "kotlin",
        label: "Kotlin",
        extensions: &["kt", "kts"],
        language_ids: &[],
        default_command: "kotlin-language-server",
        install_hint: "brew install kotlin-language-server",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "php",
        label: "PHP",
        extensions: &["php"],
        language_ids: &[],
        default_command: "intelephense --stdio",
        install_hint: "npm install -g intelephense",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "nix",
        label: "Nix",
        extensions: &["nix"],
        language_ids: &[],
        default_command: "nil",
        install_hint: "nix profile install nixpkgs#nil (or nixd)",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "dockerfile",
        label: "Dockerfile",
        extensions: &["dockerfile", "containerfile"],
        language_ids: &[],
        default_command: "docker-langserver --stdio",
        install_hint: "npm install -g dockerfile-language-server-nodejs",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "hcl",
        label: "HCL / Terraform",
        extensions: &["hcl", "tf", "tfvars"],
        language_ids: &[
            ("hcl", "hcl"),
            ("tf", "terraform"),
            ("tfvars", "terraform-vars"),
        ],
        default_command: "terraform-ls serve",
        install_hint: "brew install hashicorp/tap/terraform-ls",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "xml",
        label: "XML",
        extensions: &["xml", "svg", "plist", "csproj", "xaml", "wxs", "wxi"],
        language_ids: &[],
        default_command: "lemminx",
        install_hint: "brew install lemminx",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "protobuf",
        label: "Protobuf",
        extensions: &["proto"],
        language_ids: &[],
        default_command: "buf lsp serve",
        install_hint: "brew install bufbuild/buf/buf",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "bash",
        label: "Bash / Shell",
        extensions: &["sh", "bash", "zsh"],
        language_ids: &[],
        default_command: "bash-language-server start",
        install_hint: "npm install -g bash-language-server",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "fish",
        label: "Fish",
        extensions: &["fish"],
        language_ids: &[],
        default_command: "fish-lsp start",
        install_hint: "npm install -g fish-lsp",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "yaml",
        label: "YAML",
        extensions: &["yaml", "yml"],
        language_ids: &[],
        default_command: "yaml-language-server --stdio",
        install_hint: "npm install -g yaml-language-server",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "toml",
        label: "TOML",
        extensions: &["toml"],
        language_ids: &[],
        default_command: "taplo lsp stdio",
        install_hint: "cargo install taplo-cli --locked",
        builtin: false,
        default_format_on_save: true,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "markdown",
        label: "Markdown",
        extensions: &["md", "markdown"],
        language_ids: &[],
        default_command: "marksman server",
        install_hint: "brew install marksman",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "typst",
        label: "Typst",
        extensions: &["typ"],
        language_ids: &[],
        default_command: "tinymist",
        install_hint: "cargo install --locked tinymist-cli",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: true,
    },
    LspLanguageSpec {
        id: "latex",
        label: "LaTeX",
        extensions: &["tex", "sty", "cls"],
        language_ids: &[],
        default_command: "texlab",
        install_hint: "brew install texlab",
        builtin: false,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
    LspLanguageSpec {
        id: "scheme",
        label: "Scheme / Steel",
        extensions: &["scm", "ss", "rkt", "steel"],
        language_ids: &[],
        default_command: "builtin",
        install_hint: "Built-in in-process Steel language server",
        builtin: true,
        default_format_on_save: false,
        default_inlay_hints: false,
    },
];

/// Look up a catalog entry by language id (e.g. `"rust"`).
pub fn find_spec(id: &str) -> Option<&'static LspLanguageSpec> {
    CATALOG.iter().find(|s| s.id == id)
}

/// Default [`SavedLspConfig`] for a language id when no entry exists in
/// `settings.json`.
pub fn default_config_for(id: &str) -> SavedLspConfig {
    if let Some(spec) = find_spec(id) {
        SavedLspConfig {
            enabled: spec.builtin,
            command: None,
            format_on_save: spec.default_format_on_save,
            inlay_hints: spec.default_inlay_hints,
            code_lens: false,
            semantic_tokens: false,
        }
    } else {
        SavedLspConfig {
            enabled: false,
            command: None,
            format_on_save: false,
            inlay_hints: true,
            code_lens: false,
            semantic_tokens: false,
        }
    }
}

/// Effective launch command for `id`, taking a saved override if non-empty,
/// else the catalog default.
pub fn effective_command(id: &str, cfg: Option<&SavedLspConfig>) -> String {
    if let Some(cmd) = cfg
        .and_then(|c| c.command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return cmd.to_string();
    }
    find_spec(id)
        .map(|s| s.default_command.to_string())
        .unwrap_or_default()
}

/// Split a command string into `(program, args...)`, honoring single and double
/// quotes so executable paths or arguments containing spaces work consistently
/// across PATH detection and process spawning.
pub fn split_command(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    let mut has_token = false;
    for ch in command.chars() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
            has_token = true;
        } else if ch.is_whitespace() {
            if has_token {
                parts.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if has_token {
        parts.push(current);
    }
    parts
}

/// Extract the executable token from a shell command string (handles simple
/// leading quotes or plain whitespace separation).
pub fn command_binary(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().filter(|s| !s.is_empty())
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().filter(|s| !s.is_empty())
    } else {
        trimmed.split_whitespace().next()
    }
}

/// Check whether `command`'s binary is available on PATH (or is `"builtin"`).
/// Intended to be called off the UI thread when scanning the whole catalog.
pub fn detect_binary_on_path(command: &str) -> Option<PathBuf> {
    let bin = command_binary(command)?;
    if bin == "builtin" || bin.starts_with("builtin:") {
        return Some(PathBuf::from("builtin"));
    }

    let expanded = crate::util::expand_tilde(bin);
    let mut extra_dirs = Vec::new();

    // Common developer tool locations that GUI launches occasionally miss.
    if let Some(home) = crate::runtime::home_dir() {
        extra_dirs.push(home.join(".cargo/bin"));
        extra_dirs.push(home.join("go/bin"));
    }
    #[cfg(target_os = "macos")]
    {
        extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        extra_dirs.push(PathBuf::from("/usr/local/bin"));
    }

    crate::util::executable_find_with_extra_dirs(&expanded, &extra_dirs)
}

/// Scan PATH for every catalog language (using any overridden commands in
/// `saved`) and return `lang_id -> Option<detected_path>`.
pub fn scan_catalog_paths(
    saved: &BTreeMap<String, SavedLspConfig>,
) -> HashMap<String, Option<PathBuf>> {
    let mut out = HashMap::new();
    for spec in CATALOG {
        let cmd = effective_command(spec.id, saved.get(spec.id));
        out.insert(spec.id.to_string(), detect_binary_on_path(&cmd));
    }
    for (lang, cfg) in saved {
        if !out.contains_key(lang) {
            let cmd = effective_command(lang, Some(cfg));
            out.insert(lang.clone(), detect_binary_on_path(&cmd));
        }
    }
    out
}

/// Build the Scheme `(lsp-language …)` expression that applies `cfg` for
/// `lang` in an [`Editor`](crate::editor::Editor). Passing `cfg.enabled == false`
/// clears the server command and disables format-on-save + auto-features.
pub fn lsp_language_scheme(lang: &str, cfg: &SavedLspConfig) -> String {
    let spec = find_spec(lang);
    let mut parts = vec![format!("(lsp-language {}", steel_quote(lang))];

    if let Some(s) = spec {
        if !s.extensions.is_empty() {
            let exts: Vec<String> = s.extensions.iter().map(|e| steel_quote(e)).collect();
            parts.push(format!("'extensions '({})", exts.join(" ")));
        }
        if !s.language_ids.is_empty() {
            let pairs: Vec<String> = s
                .language_ids
                .iter()
                .map(|(ext, lid)| format!("({} . {})", steel_quote(ext), steel_quote(lid)))
                .collect();
            parts.push(format!("'language-ids '({})", pairs.join(" ")));
        }
    }

    if cfg.enabled {
        let cmd = effective_command(lang, Some(cfg));
        parts.push(format!("'command {}", steel_quote(&cmd)));
        parts.push(if cfg.format_on_save {
            "'format-on-save 'lsp".to_string()
        } else {
            "'format-on-save #f".to_string()
        });
        parts.push(format!(
            "'inlay-hints {}",
            if cfg.inlay_hints { "#t" } else { "#f" }
        ));
        parts.push(format!(
            "'code-lens {}",
            if cfg.code_lens { "#t" } else { "#f" }
        ));
        parts.push(format!(
            "'semantic-tokens {}",
            if cfg.semantic_tokens { "#t" } else { "#f" }
        ));
    } else {
        parts.push("'command \"\"".to_string());
        parts.push("'format-on-save #f".to_string());
        parts.push("'inlay-hints #f".to_string());
        parts.push("'code-lens #f".to_string());
        parts.push("'semantic-tokens #f".to_string());
    }

    format!("{})", parts.join(" "))
}

/// Snapshot of one language's live LSP state inside an `Editor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspRuntimeStatus {
    pub command: String,
    pub running: bool,
    pub ready: bool,
    pub format_on_save: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_core_languages() {
        for id in [
            "rust",
            "go",
            "typescript",
            "python",
            "c",
            "cpp",
            "java",
            "swift",
            "csharp",
            "kotlin",
            "php",
            "nix",
            "dockerfile",
            "hcl",
            "xml",
            "protobuf",
            "bash",
            "fish",
            "yaml",
            "toml",
            "markdown",
            "typst",
            "latex",
            "scheme",
        ] {
            assert!(find_spec(id).is_some(), "missing catalog entry for {id}");
        }
        assert!(find_spec("scheme").unwrap().builtin);
        assert!(!find_spec("rust").unwrap().builtin);
    }

    #[test]
    fn command_binary_handles_args_and_quotes() {
        assert_eq!(
            command_binary("typescript-language-server --stdio"),
            Some("typescript-language-server")
        );
        assert_eq!(
            command_binary("\"/opt/bin/my lsp\" --stdio"),
            Some("/opt/bin/my lsp")
        );
        assert_eq!(command_binary("   "), None);
    }

    #[test]
    fn detect_binary_treats_builtin_as_present() {
        assert_eq!(
            detect_binary_on_path("builtin"),
            Some(PathBuf::from("builtin"))
        );
        assert_eq!(
            detect_binary_on_path("definitely-not-a-real-binary-macros-12345"),
            None
        );
    }

    #[test]
    fn lsp_language_scheme_generates_enable_and_disable_forms() {
        let enabled = SavedLspConfig {
            enabled: true,
            command: Some("rust-analyzer --log-file /tmp/ra.log".into()),
            format_on_save: true,
            inlay_hints: true,
            code_lens: false,
            semantic_tokens: true,
        };
        let form = lsp_language_scheme("rust", &enabled);
        assert!(form.contains("(lsp-language \"rust\""));
        assert!(form.contains("'extensions '(\"rs\")"));
        assert!(form.contains("'command \"rust-analyzer --log-file /tmp/ra.log\""));
        assert!(form.contains("'format-on-save 'lsp"));
        assert!(form.contains("'inlay-hints #t"));
        assert!(form.contains("'code-lens #f"));
        assert!(form.contains("'semantic-tokens #t"));

        let disabled = SavedLspConfig {
            enabled: false,
            ..Default::default()
        };
        let off = lsp_language_scheme("rust", &disabled);
        assert!(off.contains("'command \"\""));
        assert!(off.contains("'format-on-save #f"));
        assert!(off.contains("'inlay-hints #f"));
    }

    #[test]
    fn scheme_lsp_language_enable_and_disable_updates_commands() {
        let (engine, _rx) = crate::script::ScriptEngine::new();
        for src in crate::runtime::startup_scripts() {
            let _ = engine.eval_collecting(src);
        }

        let on_cfg = SavedLspConfig {
            enabled: true,
            command: Some("rust-analyzer".into()),
            format_on_save: true,
            inlay_hints: true,
            code_lens: true,
            semantic_tokens: false,
        };
        let (cmds, err) = engine.eval_collecting(&lsp_language_scheme("rust", &on_cfg));
        assert!(err.is_none(), "enable error: {err:?}");
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::Lsp(crate::script::LspCmd::SetServer(l, cmd, _)) if l == "rust" && cmd == "rust-analyzer"
        )));
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::Lsp(crate::script::LspCmd::SetFormatOnSave(l, true)) if l == "rust"
        )));

        let off_cfg = SavedLspConfig {
            enabled: false,
            ..Default::default()
        };
        let (cmds, err) = engine.eval_collecting(&lsp_language_scheme("rust", &off_cfg));
        assert!(err.is_none(), "disable error: {err:?}");
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::Lsp(crate::script::LspCmd::SetServer(l, cmd, _)) if l == "rust" && cmd.is_empty()
        )));
        assert!(cmds.iter().any(|c| matches!(
            c,
            crate::script::EditorCommand::Lsp(crate::script::LspCmd::SetFormatOnSave(l, false)) if l == "rust"
        )));
    }

    #[test]
    fn split_command_handles_quoted_paths_with_spaces() {
        assert_eq!(
            split_command("  \"/opt/my lsp/bin\" --stdio '--flag=a b'"),
            vec!["/opt/my lsp/bin", "--stdio", "--flag=a b"]
        );
    }
}
