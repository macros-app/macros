//! Script engine and bundled Scheme library tests, split by domain.

pub(super) mod helpers;

mod completion_and_help;
mod core_primitives;
mod dap_and_test_runner;
mod dired_fs;
mod git_magit;
mod modal_and_editing;
mod modes_and_abbrevs;
mod org_and_markdown;
mod plot;
mod secrets;
mod workspace_ui;

use super::*;

/// Each bundled script loads with ONLY its declared dependencies — a fresh
/// engine per file, so a missing `;; requires:` entry fails here even when the
/// real startup order happens to load the dependency first.
#[test]
fn each_startup_script_loads_with_only_declared_deps() {
    for script in crate::runtime::bundled_scripts() {
        assert!(
            crate::runtime::parse_requires(script.source).is_some(),
            "scheme/{}.scm has no `;; requires:` header (use `;; requires:` for none)",
            script.name
        );
        let (engine, _rx) = ScriptEngine::new();
        for src in crate::runtime::script_with_deps(script.name) {
            if let Err(e) = engine.eval(src) {
                panic!(
                    "scheme/{}.scm failed to load with only its declared deps \
                     (missing a `;; requires:` entry?): {e}",
                    script.name
                );
            }
        }
    }
}
