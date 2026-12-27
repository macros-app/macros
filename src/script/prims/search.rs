//! Fast search: ripgrep as a library, configured from Scheme (see
//! `SearchConfig`).

use std::sync::{Arc, Mutex};
use macros_scheme::SchemeValue;

use super::*;

/// Scheme-configurable options for the ripgrep-library search primitives
/// (`walk-files` / `grep-files`). Lives on the engine thread, shared among the
/// search register_fns. Defaults match ripgrep's sensible behaviour
/// (gitignore-aware, skip hidden).
#[derive(Clone)]
struct SearchConfig {
    /// Extra exclude globs, e.g. `"target"`, `"*.lock"` (added as `!glob`).
    excludes: Vec<String>,
    /// Whitelist globs — if non-empty, only matching files are walked.
    includes: Vec<String>,
    hidden: bool,
    follow_links: bool,
    respect_gitignore: bool,
    max_depth: Option<usize>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            excludes: Vec::new(),
            includes: Vec::new(),
            hidden: false,
            follow_links: false,
            respect_gitignore: true,
            max_depth: None,
        }
    }
}

/// Build ripgrep's gitignore-aware walker for `dir` under the current config.
fn build_walk(dir: &str, config: &SearchConfig) -> ignore::Walk {
    let dir = crate::util::expand_tilde(dir);
    let mut wb = ignore::WalkBuilder::new(&dir);
    wb.hidden(!config.hidden)
        .git_ignore(config.respect_gitignore)
        .git_global(config.respect_gitignore)
        .git_exclude(config.respect_gitignore)
        .ignore(config.respect_gitignore)
        .follow_links(config.follow_links)
        .max_depth(config.max_depth);
    if !config.includes.is_empty() || !config.excludes.is_empty() {
        let mut ob = ignore::overrides::OverrideBuilder::new(&dir);
        for inc in &config.includes {
            let _ = ob.add(inc);
        }
        for exc in &config.excludes {
            let _ = ob.add(&format!("!{exc}"));
        }
        if let Ok(ov) = ob.build() {
            wb.overrides(ov);
        }
    }
    wb.build()
}

pub(in crate::script) fn register(reg: &mut Registrar, _ctx: &EngineShared) {
    reg.section(Section::Search);
    // --- Fast search (ripgrep as a library, Scheme-configurable) ----------
    // The config lives entirely on this (engine) thread; the register_fns share
    // it. Users tune it in init.scm: (search-exclude "target"),
    // (set-search-option "hidden" "true"), etc.
    {
        let search: Arc<Mutex<SearchConfig>> = Arc::new(Mutex::new(SearchConfig::default()));
        {
            let s = search.clone();
            reg.register_fn("search-exclude", move |glob: String| {
                lock_recover(&s).excludes.push(glob);
            });
        }
        {
            let s = search.clone();
            reg.register_fn("search-include", move |glob: String| {
                lock_recover(&s).includes.push(glob);
            });
        }
        {
            let s = search.clone();
            reg.register_fn("search-reset", move || {
                *lock_recover(&s) = SearchConfig::default();
            });
        }
        {
            let s = search.clone();
            reg.register_fn("set-search-option", move |key: String, value: SchemeValue| {
                let v = option_from_steelval(&value);
                let mut c = lock_recover(&s);
                match key.as_str() {
                    "hidden" => c.hidden = v.truthy(),
                    "follow-symlinks" => c.follow_links = v.truthy(),
                    "respect-gitignore" => c.respect_gitignore = v.truthy(),
                    "max-depth" => c.max_depth = v.as_usize(),
                    _ => {}
                }
            });
        }
        {
            // `(walk-files dir)` → file paths under `dir`, gitignore-aware.
            let s = search.clone();
            reg.register_fn("walk-files", move |dir: String| -> Vec<String> {
                let config = lock_recover(&s).clone();
                build_walk(&dir, &config)
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
                    .map(|e| e.path().to_string_lossy().into_owned())
                    .collect()
            });
        }
        {
            // `(grep-files dir regex)` → `"path:line:text"` matches.
            let s = search.clone();
            reg.register_fn(
                "grep-files",
                move |dir: String, pattern: String| -> Vec<String> {
                    let config = lock_recover(&s).clone();
                    grep_walk(&dir, &pattern, &config).unwrap_or_default()
                },
            );
        }
        {
            // `(grep-files-in dir regex glob recursive?)` — `grep-files` for
            // M-x grep / rgrep / lgrep: only files whose name matches `glob`
            // ("" or "*" = all), and with `recursive?` #f only `dir` itself.
            // An invalid regexp is an error (grep-files returns no matches).
            let s = search.clone();
            reg.register_fn(
                "grep-files-in",
                move |dir: String,
                      pattern: String,
                      glob: String,
                      recursive: bool|
                      -> Result<Vec<String>, String> {
                    let mut config = lock_recover(&s).clone();
                    let glob = glob.trim();
                    if !glob.is_empty() && glob != "*" {
                        config.includes = glob.split_whitespace().map(String::from).collect();
                    }
                    if !recursive {
                        config.max_depth = Some(1);
                    }
                    grep_walk(&dir, &pattern, &config)
                },
            );
        }
    }
}

/// Every `"path:line:text"` match of `pattern` under `dir` (see `build_walk`).
fn grep_walk(dir: &str, pattern: &str, config: &SearchConfig) -> Result<Vec<String>, String> {
    let matcher = grep_regex::RegexMatcher::new(pattern)
        .map_err(|e| format!("Invalid regexp {pattern:?}: {e}"))?;
    let mut searcher = grep_searcher::SearcherBuilder::new()
        .line_number(true)
        .build();
    let mut results: Vec<String> = Vec::new();
    for entry in build_walk(dir, config).filter_map(|e| e.ok()) {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path().to_path_buf();
        let path_str = path.to_string_lossy().into_owned();
        let out = &mut results;
        let _ = searcher.search_path(
            &matcher,
            &path,
            grep_searcher::sinks::UTF8(move |lnum, line| {
                out.push(format!("{}:{}:{}", path_str, lnum, line.trim_end()));
                Ok(true)
            }),
        );
    }
    Ok(results)
}
