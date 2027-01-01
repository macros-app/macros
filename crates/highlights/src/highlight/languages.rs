//! Bundled tree-sitter grammars, highlight/indent/injection queries, and language lookup.

use std::cell::RefCell;
use std::collections::HashMap;

use tree_sitter::{Language, Node, Parser, Query};
use tree_sitter_language::LanguageFn;

use super::injection::Injection;
use super::tree::face_for_capture;
use super::{Highlighter, IndentKind, IndentQuery, outdent_literals};

macro_rules! vendored_grammar {
    ($mod_name:ident, $extern_fn:ident) => {
        mod $mod_name {
            use tree_sitter_language::LanguageFn;
            unsafe extern "C" {
                fn $extern_fn() -> *const ();
            }
            // SAFETY: `$extern_fn` is the C entry point compiled from the
            // vendored tree-sitter grammar in `build.rs` and returns a valid
            // static `TSLanguage` pointer.
            pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw($extern_fn) };
        }
    };
}

vendored_grammar!(mermaid, tree_sitter_mermaid);
vendored_grammar!(racket, tree_sitter_racket);

pub(super) struct LangSpec {
    pub(super) id: &'static str,
    language: LanguageFn,
    highlights: &'static str,
    /// Structural-indent query (`indents.scm`), or `None` to fall back to
    /// copy-previous-line indentation (Lisps use a dedicated aligner instead).
    indent: Option<&'static str>,
    /// File extensions that open in this language (case-sensitive, no dot).
    pub(super) extensions: &'static [&'static str],
    /// Exact basenames that open in this language — extensionless config
    /// files like Dune's `dune` / `dune-project`, which the extension column
    /// can never match. Checked before extensions in `language_for_path`.
    filenames: &'static [&'static str],
    /// Fenced-block info-string tags (lowercased) that inject this language
    /// into markdown. Empty for languages that are never injected (markdown
    /// itself is excluded so a nested ```markdown block can't recurse).
    injection_tags: &'static [&'static str],
}

pub(super) const LANGUAGES: &[LangSpec] = &[
    LangSpec {
        id: "scheme",
        // A Steel-aware highlights query (richer than the crate's stock R7RS
        // `HIGHLIGHTS_QUERY`, which left most Steel code uncolored).
        language: tree_sitter_scheme::LANGUAGE,
        highlights: include_str!("../../grammars/queries/scheme.scm"),
        indent: None,
        extensions: &["scm", "ss", "sld", "sls", "steel"],
        // Dune build files are plain s-expressions; the scheme grammar parses
        // them and the Lisp aligner indents them.
        filenames: &["dune", "dune-project", "dune-workspace"],
        injection_tags: &["scheme", "scm", "lisp"],
    },
    LangSpec {
        id: "rust",
        language: tree_sitter_rust::LANGUAGE,
        highlights: tree_sitter_rust::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/rust.scm")),
        extensions: &["rs"],
        filenames: &[],
        injection_tags: &["rust", "rs"],
    },
    LangSpec {
        id: "python",
        language: tree_sitter_python::LANGUAGE,
        highlights: tree_sitter_python::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/python.scm")),
        extensions: &["py", "pyi"],
        filenames: &[],
        injection_tags: &["python", "py"],
    },
    LangSpec {
        id: "javascript",
        // The crate's `HIGHLIGHT_QUERY` opens with blanket identifier/property
        // rules that out-rank every context rule in this engine, leaving
        // function names and calls uncolored. Ours is adapted to the engine
        // (the sibling of typescript.scm, minus the type layer, plus JSX).
        language: tree_sitter_javascript::LANGUAGE,
        highlights: include_str!("../../grammars/queries/javascript.scm"),
        indent: Some(include_str!(
            "../../grammars/queries/indents/javascript.scm"
        )),
        extensions: &["js", "jsx", "mjs", "cjs"],
        filenames: &[],
        injection_tags: &["javascript", "js", "jsx", "mjs"],
    },
    LangSpec {
        id: "json",
        language: tree_sitter_json::LANGUAGE,
        highlights: tree_sitter_json::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/json.scm")),
        extensions: &["json"],
        filenames: &[],
        injection_tags: &["json"],
    },
    LangSpec {
        id: "c",
        language: tree_sitter_c::LANGUAGE,
        highlights: tree_sitter_c::HIGHLIGHT_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/c.scm")),
        extensions: &["c", "h"],
        filenames: &[],
        injection_tags: &["c", "h"],
    },
    LangSpec {
        id: "cpp",
        language: tree_sitter_cpp::LANGUAGE,
        highlights: tree_sitter_cpp::HIGHLIGHT_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/cpp.scm")),
        extensions: &["cc", "cpp", "cxx", "hpp", "hh", "hxx"],
        filenames: &[],
        injection_tags: &["cpp", "c++", "cc", "cxx", "hpp"],
    },
    LangSpec {
        id: "go",
        language: tree_sitter_go::LANGUAGE,
        highlights: tree_sitter_go::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/go.scm")),
        extensions: &["go"],
        filenames: &[],
        injection_tags: &["go"],
    },
    LangSpec {
        id: "html",
        language: tree_sitter_html::LANGUAGE,
        highlights: tree_sitter_html::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/html.scm")),
        extensions: &["html", "htm"],
        filenames: &[],
        injection_tags: &["html"],
    },
    LangSpec {
        id: "css",
        language: tree_sitter_css::LANGUAGE,
        highlights: tree_sitter_css::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/css.scm")),
        extensions: &["css"],
        filenames: &[],
        injection_tags: &["css"],
    },
    LangSpec {
        id: "bash",
        language: tree_sitter_bash::LANGUAGE,
        highlights: tree_sitter_bash::HIGHLIGHT_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/bash.scm")),
        extensions: &["sh", "bash", "zsh"],
        filenames: &[],
        injection_tags: &["bash", "sh", "shell", "zsh", "console"],
    },
    LangSpec {
        id: "typescript",
        // The crate's `HIGHLIGHTS_QUERY` is only the TypeScript *addition* —
        // upstream layers it on the JavaScript query, so alone it left most
        // TS code uncolored. Ours is the full combined query.
        language: tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        highlights: include_str!("../../grammars/queries/typescript.scm"),
        indent: Some(include_str!(
            "../../grammars/queries/indents/typescript.scm"
        )),
        extensions: &["ts"],
        filenames: &[],
        injection_tags: &["typescript", "ts"],
    },
    LangSpec {
        id: "tsx",
        // The TypeScript base plus the JSX-only rules (those node kinds don't
        // exist in the plain TypeScript grammar, so they live in their own file).
        language: tree_sitter_typescript::LANGUAGE_TSX,
        highlights: concat!(
            include_str!("../../grammars/queries/typescript.scm"),
            include_str!("../../grammars/queries/tsx.scm"),
        ),
        indent: Some(include_str!("../../grammars/queries/indents/tsx.scm")),
        extensions: &["tsx"],
        filenames: &[],
        injection_tags: &["tsx"],
    },
    LangSpec {
        id: "java",
        language: tree_sitter_java::LANGUAGE,
        highlights: tree_sitter_java::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/java.scm")),
        extensions: &["java"],
        filenames: &[],
        injection_tags: &["java"],
    },
    LangSpec {
        id: "ruby",
        language: tree_sitter_ruby::LANGUAGE,
        highlights: tree_sitter_ruby::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/ruby.scm")),
        extensions: &["rb"],
        filenames: &[],
        injection_tags: &["ruby", "rb"],
    },
    LangSpec {
        id: "lua",
        language: tree_sitter_lua::LANGUAGE,
        highlights: tree_sitter_lua::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/lua.scm")),
        extensions: &["lua"],
        filenames: &[],
        injection_tags: &["lua"],
    },
    LangSpec {
        id: "yaml",
        language: tree_sitter_yaml::LANGUAGE,
        highlights: tree_sitter_yaml::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/yaml.scm")),
        extensions: &["yaml", "yml"],
        filenames: &[],
        injection_tags: &["yaml", "yml"],
    },
    LangSpec {
        id: "toml",
        language: tree_sitter_toml_ng::LANGUAGE,
        highlights: tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["toml"],
        filenames: &[],
        injection_tags: &["toml"],
    },
    LangSpec {
        id: "markdown",
        // Markdown is a split block/inline grammar; we highlight block structure
        // (headings, code fences, lists) with the block parser.
        language: tree_sitter_md::LANGUAGE,
        highlights: tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        indent: None,
        extensions: &["md", "markdown"],
        filenames: &[],
        injection_tags: &[],
    },
    LangSpec {
        id: "zig",
        language: tree_sitter_zig::LANGUAGE,
        highlights: tree_sitter_zig::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/zig.scm")),
        extensions: &["zig"],
        filenames: &[],
        injection_tags: &["zig"],
    },
    LangSpec {
        id: "r",
        language: tree_sitter_r::LANGUAGE,
        highlights: tree_sitter_r::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/r.scm")),
        extensions: &["r", "R"],
        filenames: &[],
        injection_tags: &["r"],
    },
    LangSpec {
        id: "ocaml",
        language: tree_sitter_ocaml::LANGUAGE_OCAML,
        highlights: tree_sitter_ocaml::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/ocaml.scm")),
        extensions: &["ml", "mli"],
        filenames: &[],
        injection_tags: &["ocaml", "ml"],
    },
    LangSpec {
        id: "haskell",
        language: tree_sitter_haskell::LANGUAGE,
        highlights: tree_sitter_haskell::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/haskell.scm")),
        extensions: &["hs"],
        filenames: &[],
        injection_tags: &["haskell", "hs"],
    },
    LangSpec {
        id: "scala",
        language: tree_sitter_scala::LANGUAGE,
        highlights: tree_sitter_scala::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/scala.scm")),
        extensions: &["scala", "sc", "sbt"],
        filenames: &[],
        injection_tags: &["scala", "sc"],
    },
    LangSpec {
        id: "clojure",
        language: tree_sitter_clojure_orchard::LANGUAGE,
        highlights: tree_sitter_clojure_orchard::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["clj", "cljs", "cljc", "edn"],
        filenames: &[],
        injection_tags: &["clojure", "clj", "cljs", "cljc", "edn"],
    },
    LangSpec {
        id: "sql",
        language: tree_sitter_sequel::LANGUAGE,
        highlights: tree_sitter_sequel::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["sql"],
        filenames: &[],
        injection_tags: &["sql"],
    },
    LangSpec {
        id: "elixir",
        language: tree_sitter_elixir::LANGUAGE,
        highlights: tree_sitter_elixir::HIGHLIGHTS_QUERY,
        indent: Some(include_str!("../../grammars/queries/indents/elixir.scm")),
        extensions: &["ex", "exs"],
        filenames: &[],
        injection_tags: &["elixir", "ex", "exs"],
    },
    LangSpec {
        id: "powershell",
        language: tree_sitter_powershell::LANGUAGE,
        highlights: tree_sitter_powershell::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["ps1", "psm1", "psd1"],
        filenames: &[],
        injection_tags: &["powershell", "pwsh", "ps1"],
    },
    // LaTeX, Typst, and Mermaid bundle no highlights query with the parser,
    // so we vendor nvim-treesitter's under `grammars/queries/`. (LaTeX/Typst
    // parsers come from the `codebook-*` crates; Mermaid from build.rs.)
    LangSpec {
        id: "latex",
        language: codebook_tree_sitter_latex::LANGUAGE,
        highlights: include_str!("../../grammars/queries/latex.scm"),
        indent: None,
        extensions: &["tex", "sty", "cls"],
        filenames: &[],
        injection_tags: &[],
    },
    LangSpec {
        id: "typst",
        language: codebook_tree_sitter_typst::LANGUAGE,
        highlights: include_str!("../../grammars/queries/typst.scm"),
        indent: None,
        extensions: &["typ"],
        filenames: &[],
        injection_tags: &[],
    },
    LangSpec {
        id: "mermaid",
        language: mermaid::LANGUAGE,
        highlights: include_str!("../../grammars/queries/mermaid.scm"),
        indent: None,
        extensions: &["mmd", "mermaid"],
        filenames: &[],
        injection_tags: &[],
    },
    // Racket has its own grammar (`.rkt`); Steel/Scheme files still use the
    // `scheme` grammar above. Query mirrors scheme.scm's classic-Lisp style.
    LangSpec {
        id: "racket",
        language: racket::LANGUAGE,
        highlights: include_str!("../../grammars/queries/racket.scm"),
        indent: None,
        extensions: &["rkt"],
        filenames: &[],
        injection_tags: &["racket", "rkt"],
    },
    LangSpec {
        id: "swift",
        language: tree_sitter_swift::LANGUAGE,
        highlights: tree_sitter_swift::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["swift"],
        filenames: &[],
        injection_tags: &["swift"],
    },
    LangSpec {
        id: "csharp",
        language: tree_sitter_c_sharp::LANGUAGE,
        highlights: tree_sitter_c_sharp::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["cs"],
        filenames: &[],
        injection_tags: &["csharp", "c#", "cs"],
    },
    LangSpec {
        id: "kotlin",
        language: arborium_kotlin::language(),
        highlights: arborium_kotlin::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["kt", "kts"],
        filenames: &[],
        injection_tags: &["kotlin", "kt", "kts"],
    },
    LangSpec {
        id: "php",
        language: tree_sitter_php::LANGUAGE_PHP,
        highlights: tree_sitter_php::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["php"],
        filenames: &[],
        injection_tags: &["php"],
    },
    LangSpec {
        id: "nix",
        language: tree_sitter_nix::LANGUAGE,
        highlights: tree_sitter_nix::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["nix"],
        filenames: &[],
        injection_tags: &["nix"],
    },
    LangSpec {
        id: "dockerfile",
        language: arborium_dockerfile::language(),
        highlights: arborium_dockerfile::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["dockerfile", "containerfile"],
        filenames: &["Dockerfile", "Containerfile"],
        injection_tags: &["dockerfile", "docker", "containerfile"],
    },
    LangSpec {
        id: "makefile",
        language: tree_sitter_make::LANGUAGE,
        highlights: tree_sitter_make::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["mk", "mak"],
        filenames: &["Makefile", "makefile", "GNUmakefile"],
        injection_tags: &["makefile", "make", "mk"],
    },
    LangSpec {
        id: "xml",
        language: tree_sitter_xml::LANGUAGE_XML,
        highlights: tree_sitter_xml::XML_HIGHLIGHT_QUERY,
        indent: None,
        extensions: &["xml", "svg", "plist", "csproj", "xaml", "wxs", "wxi"],
        filenames: &[],
        injection_tags: &["xml", "svg"],
    },
    LangSpec {
        id: "protobuf",
        language: tree_sitter_proto::LANGUAGE,
        highlights: tree_sitter_proto::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["proto"],
        filenames: &[],
        injection_tags: &["protobuf", "proto"],
    },
    LangSpec {
        id: "hcl",
        language: arborium_hcl::language(),
        highlights: arborium_hcl::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["hcl", "tf", "tfvars"],
        filenames: &[],
        injection_tags: &["hcl", "terraform", "tf"],
    },
    LangSpec {
        id: "fish",
        language: arborium_fish::language(),
        highlights: arborium_fish::HIGHLIGHTS_QUERY,
        indent: None,
        extensions: &["fish"],
        filenames: &[],
        injection_tags: &["fish"],
    },
];

/// The ids in [`LANGUAGES`], as a const array so [`BUNDLED_LANGUAGES`] keeps
/// its `&[&str]` shape without a second hand-maintained list.
const fn bundled_ids() -> [&'static str; LANGUAGES.len()] {
    let mut out = [""; LANGUAGES.len()];
    let mut i = 0;
    while i < LANGUAGES.len() {
        out[i] = LANGUAGES[i].id;
        i += 1;
    }
    out
}

/// Every language id with a bundled grammar — derived from `LANGUAGES`. The
/// grammar-load tests iterate it, and Scheme reads it via `(bundled-languages)`
/// to generate an `<id>-mode` M-x command per language (see language-modes.scm).
pub const BUNDLED_LANGUAGES: &[&str] = &bundled_ids();

/// The bundled language claiming file extension `ext` (case-sensitive, no
/// dot), if any. The extension side of `language_for_path`, which also
/// consults the runtime-installed grammar registry on a miss.
pub fn language_for_extension(ext: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|spec| spec.extensions.contains(&ext))
        .map(|spec| spec.id)
}

/// The bundled language claiming exact file basename `name` (case-sensitive),
/// if any. The filename side of `language_for_path` — how extensionless config
/// files like `dune-project` get a language.
pub fn language_for_filename(name: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|spec| spec.filenames.contains(&name))
        .map(|spec| spec.id)
}

impl Highlighter {
    /// Build a highlighter from a grammar's `LanguageFn` and highlight query, or
    /// `None` if the grammar/query won't load. This is grammar-agnostic: capture
    /// names map to faces by `face_for_capture`, so any standard tree-sitter
    /// highlights query works.
    pub fn new(language_fn: LanguageFn, query: &str) -> Option<Self> {
        let language = Language::new(language_fn);
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let query = Query::new(&language, query).ok()?;
        let capture_faces = query
            .capture_names()
            .iter()
            .map(|name| face_for_capture(name))
            .collect();
        Some(Self {
            parser,
            query,
            tree: None,
            language,
            capture_faces,
            injection: None,
            indent: None,
        })
    }

    /// Build a Scheme highlighter, or `None` if the grammar/query won't load.
    pub fn scheme() -> Option<Self> {
        Self::for_language("scheme")
    }

    /// A highlighter for a language id, or `None` when nothing provides it.
    /// Bundled grammars win; otherwise we fall back to a
    /// runtime-installed grammar from the [`crate::grammar`] registry (a user
    /// language macros downloaded and compiled). Wired from file extensions by
    /// `language_for_path` and the active mode's language.
    pub fn for_language(language: &str) -> Option<Self> {
        if let Some((lang, query)) = grammar(language) {
            let mut hl = Self::new(lang, query)?;
            if let Some(src) = injection_query(language) {
                hl.injection = build_injection(&hl.language, src);
            }
            if let Some(src) = indent_query(language) {
                hl.indent = build_indent(&hl.language, src);
            }
            return Some(hl);
        }
        // Runtime-installed grammar: owns its highlights query as a `String`.
        // No injection wiring — only the bundled markdown grammar injects. An
        // `indents.scm` in the grammar repo enables structural auto-indent.
        let (lang, query) = crate::grammar::installed(language)?;
        let mut hl = Self::new(lang, &query)?;
        if let Some(src) = crate::grammar::installed_indent(language) {
            hl.indent = build_indent(&hl.language, &src);
        }
        Some(hl)
    }
}

/// The injection-detection query for a grammar that embeds other languages, or
/// `None`. Markdown fenced code blocks carry a language tag and content we color
/// with that language's own grammar.
fn injection_query(language: &str) -> Option<&'static str> {
    match language {
        "markdown" => Some(
            "(fenced_code_block \
               (info_string (language) @injection.language) \
               (code_fence_content) @injection.content)",
        ),
        _ => None,
    }
}

/// Compile an injection query and locate its `@injection.language` /
/// `@injection.content` captures. `None` if the query won't compile or is
/// missing either capture.
fn build_injection(language: &Language, src: &str) -> Option<Injection> {
    let query = Query::new(language, src).ok()?;
    let names = query.capture_names();
    let idx = |want: &str| names.iter().position(|n| *n == want).map(|i| i as u32);
    Some(Injection {
        lang_capture: idx("injection.language")?,
        content_capture: idx("injection.content")?,
        query,
        cache: RefCell::new(HashMap::new()),
        spans: RefCell::new(HashMap::new()),
    })
}

/// The bundled structural-indent query (`indents.scm`) for a language id, or
/// `None`. Languages without one fall back to copy-previous-line indentation;
/// Lisps are handled by a dedicated aligner in the editor, not here. Derived
/// from the `indent` column of [`LANGUAGES`].
pub(super) fn indent_query(language: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|spec| spec.id == language)?.indent
}

/// Compile an indent query and record the indent kind of each capture, or `None`
/// if it won't compile against this grammar (the language then falls back to
/// copy-previous-line indentation rather than breaking).
pub(super) fn build_indent(language: &Language, src: &str) -> Option<IndentQuery> {
    let query = Query::new(language, src).ok()?;
    let kinds = query
        .capture_names()
        .iter()
        .map(|name| match *name {
            "indent" => Some(IndentKind::Indent),
            "indent.always" => Some(IndentKind::IndentAlways),
            "outdent" | "outdent.always" => Some(IndentKind::Outdent),
            "extend" => Some(IndentKind::Extend),
            _ => None,
        })
        .collect();
    let align_idx = query.capture_index_for_name("align");
    let anchor_idx = query.capture_index_for_name("anchor");
    Some(IndentQuery {
        query,
        kinds,
        align_idx,
        anchor_idx,
        outdent_tokens: outdent_literals(src),
    })
}

/// Whether `n`'s final token is a MISSING one the parser supplied.
pub(super) fn ends_missing(n: Node) -> bool {
    let mut last = n;
    while let Some(c) = last.child(last.child_count().wrapping_sub(1)) {
        last = c;
    }
    last != n && last.is_missing()
}

/// Whether the `@extend` scope `n` is already terminated before `ref_byte`:
/// an `@outdent` keyword (`end`, `until`) that ends at or before it closes it —
/// as its final token (Ruby's `while` keeps its `end` inside a nested `do`
/// node) or as its last keyword child. Scopes with no such terminator (a Python
/// `def`, a `case x:` label) never close this way.
pub(super) fn extend_closed(n: Node, ref_byte: usize, outdent_starts: &[usize]) -> bool {
    // Keyword terminators only: a bracket closer that happens to be the last
    // token so far (the `)` of a bash `pattern)`) ends nothing. A MISSING one
    // is the parser's guess at an unfinished block (`def f` ⏎): nothing has
    // closed.
    let terminates = |t: Node| {
        !t.is_named()
            && t.kind().starts_with(|ch: char| ch.is_ascii_alphabetic())
            && !t.is_missing()
            && t.end_byte() <= ref_byte
            && outdent_starts.contains(&t.start_byte())
    };
    // The scope's final token (`… end`)…
    let mut last = n;
    while let Some(c) = last.child(last.child_count().wrapping_sub(1)) {
        last = c;
    }
    if last != n && terminates(last) {
        return true;
    }
    // …or a closing NODE as its last child (HTML's `</div>` end tag)…
    if let Some(c) = n.child(n.child_count().wrapping_sub(1))
        && c.is_named()
        && c.end_byte() <= ref_byte
        && outdent_starts.contains(&c.start_byte())
    {
        return true;
    }
    // …or its last keyword child, when an expression trails it
    // (`repeat … until cond`).
    let mut i = n.child_count();
    while i > 0 {
        i -= 1;
        if let Some(c) = n.child(i)
            && !c.is_named()
        {
            return terminates(c);
        }
    }
    false
}

/// Map a fenced-block info-string tag (`rust`, `rs`, `py`, `c++`, …) to a
/// bundled grammar id, or `None` if we don't bundle it. Derived from the
/// `injection_tags` column of [`LANGUAGES`]; markdown lists no tags so a
/// nested ```markdown block can't recurse.
pub(super) fn injection_lang_id(tag: &str) -> Option<&'static str> {
    let tag = tag.trim().to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|spec| spec.injection_tags.contains(&tag.as_str()))
        .map(|spec| spec.id)
}

/// The bundled `(LanguageFn, highlights-query)` for a language id, if any.
/// Derived from [`LANGUAGES`] — adding a language is a single entry there plus
/// its grammar crate in Cargo.toml.
pub(super) fn grammar(language: &str) -> Option<(LanguageFn, &'static str)> {
    LANGUAGES
        .iter()
        .find(|spec| spec.id == language)
        .map(|spec| (spec.language, spec.highlights))
}

/// Every bundled language id paired with its registered file extensions.
pub fn bundled_extensions() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    LANGUAGES.iter().map(|spec| (spec.id, spec.extensions))
}
