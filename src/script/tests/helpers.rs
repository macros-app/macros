//! Shared test helpers for `src/script/*_tests.rs` and `src/script/tests/*`.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::*;

/// Scratch directory removed on drop, isolated by PID and atomic sequence.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("macros-{prefix}-{}-{n}", std::process::id(),));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Temporary git repository with user.name/email configured, cleaned up on drop.
pub(crate) struct TestGitRepo {
    dir: TempDir,
}

impl TestGitRepo {
    pub(crate) fn new(prefix: &str) -> Self {
        Self::with_author(prefix, "t", "t@t")
    }

    pub(crate) fn with_author(prefix: &str, name: &str, email: &str) -> Self {
        let dir = TempDir::new(prefix);
        let repo = Self { dir };
        repo.git(&["init", "-q"]);
        repo.git(&["config", "user.email", email]);
        repo.git(&["config", "user.name", name]);
        repo
    }

    pub(crate) fn str_path(&self) -> &str {
        self.dir.to_str().unwrap()
    }

    pub(crate) fn git(&self, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("-C")
            .arg(self.str_path())
            .args(args)
            .output()
            .expect("git")
    }
}

impl Deref for TestGitRepo {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.dir
    }
}

impl AsRef<Path> for TestGitRepo {
    fn as_ref(&self) -> &Path {
        &self.dir
    }
}

/// A unique, empty persistence dir for one test engine. Tests must NOT share a
/// stub path (even an "unwritable" one like /nonexistent-…): CI runs as root,
/// where the shared path silently becomes real, so one test's
/// `perspective-save` leaks perspectives into every later test's
/// `perspective-load`. Unique per call; pre-cleaned so reruns start empty.
pub(crate) fn fresh_persistence_dir() -> String {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("macros-test-persist-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_str().unwrap().to_string()
}

/// Load bundled `scheme/<name>.scm` into `engine` after everything its
/// `;; requires:` header pulls in (transitively, in startup order), so a test
/// needn't hand-list the dependency graph. Returns the module's own result
/// (its emitted commands), like evaluating the file directly.
pub(crate) fn load_with_deps(engine: &ScriptEngine, name: &str) -> EvalResult {
    let mut last = None;
    for src in crate::runtime::script_with_deps(name) {
        last = Some(
            engine
                .eval(src)
                .unwrap_or_else(|e| panic!("loading {name} and its deps: {e}")),
        );
    }
    last.expect("script_with_deps always ends with the script itself")
}

/// Engine with all bundled startup scripts loaded.
pub(crate) fn engine_with_startup() -> ScriptEngine {
    let (engine, _rx) = ScriptEngine::new();
    for src in crate::runtime::startup_scripts() {
        engine.eval(src).unwrap();
    }
    engine
}

/// Evaluate `src` and return its emitted commands, panicking on error.
pub(crate) fn eval_cmds(engine: &ScriptEngine, src: &str) -> Vec<EditorCommand> {
    engine
        .eval(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"))
        .commands
}

/// Evaluate `src` and return its printed value (or empty string), panicking on error.
pub(crate) fn eval_val(engine: &ScriptEngine, src: &str) -> String {
    engine
        .eval(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"))
        .value
        .unwrap_or_default()
}

/// Extract all `EditorCommand::Message` payloads from `cmds`.
pub(crate) fn messages(cmds: &[EditorCommand]) -> Vec<String> {
    cmds.iter()
        .filter_map(|c| match c {
            EditorCommand::Message(m) => Some(m.clone()),
            _ => None,
        })
        .collect()
}

/// Run an interactive command, then answer its minibuffer prompt with `input`.
pub(crate) fn answer_prompt(
    engine: &ScriptEngine,
    command: &str,
    input: &str,
) -> Vec<EditorCommand> {
    let callback = match eval_cmds(engine, command).as_slice() {
        [EditorCommand::ReadString { callback, .. }] => callback.clone(),
        other => panic!("{command}: expected one ReadString, got {other:?}"),
    };
    eval_cmds(engine, &format!("({callback} {input:?})"))
}

/// Find the rendered text of `buffer` in `cmds`.
pub(crate) fn rendered_buffer<'a>(cmds: &'a [EditorCommand], buffer: &str) -> Option<&'a str> {
    cmds.iter().find_map(|c| match c {
        EditorCommand::RenderBuffer { name, text, .. } if name == buffer => Some(text.as_str()),
        _ => None,
    })
}
