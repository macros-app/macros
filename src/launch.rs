//! Files the OS asks Macros to open: command-line paths (`macros a.rs`, the
//! Linux `.desktop` file's `Exec=macros %F`, Windows "Open with") and macOS
//! Finder opens, which arrive as `application:openURLs:` events instead of argv.
//!
//! Paths that arrive before the first window has finished startup are queued
//! and opened right after its `after-init-hook` (session restore), so a
//! restored desktop can't bury them. The queue also tells session.scm the
//! launch was on explicit files (`command-line-files`), which keeps it from
//! restoring or claiming the saved desktop. Once startup is done, new paths are
//! handed back to the caller to open straight away.

use std::path::PathBuf;
use std::sync::Mutex;

struct State {
    pending: Vec<PathBuf>,
    /// The first window has drained the queue; later paths open immediately.
    ready: bool,
    /// Optional `--attach <url-or-pair-uri>` queued for the first window.
    mux_attach: Option<String>,
    /// Optional `--mux-name <hostname>` CLI override.
    mux_name: Option<String>,
    /// Optional `--mux-ephemeral` CLI override.
    mux_ephemeral: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    pending: Vec::new(),
    ready: false,
    mux_attach: None,
    mux_name: None,
    mux_ephemeral: false,
});

/// Record mux CLI flags parsed at launch (`--attach`, `--mux-name`, `--mux-ephemeral`).
pub fn set_mux_cli(attach: Option<String>, mux_name: Option<String>, ephemeral: bool) {
    let mut state = STATE.lock().unwrap();
    state.mux_attach = attach;
    state.mux_name = mux_name;
    state.mux_ephemeral = ephemeral;
}

/// Drain the startup `--attach` target for the first window (if any).
pub fn take_mux_attach() -> Option<String> {
    STATE.lock().unwrap().mux_attach.take()
}

/// True while startup is still launching an explicit `--attach` session (tells
/// `session.scm` not to restore or overwrite the saved local desktop).
pub fn is_mux_attach_launch() -> bool {
    STATE.lock().unwrap().mux_attach.is_some()
}

/// CLI `--mux-name` override, if provided.
pub fn mux_name_override() -> Option<String> {
    STATE.lock().unwrap().mux_name.clone()
}

/// CLI `--mux-ephemeral` override.
pub fn mux_ephemeral_override() -> bool {
    STATE.lock().unwrap().mux_ephemeral
}

/// The non-flag command-line arguments, as paths.
#[allow(dead_code)]
pub fn args() -> Vec<PathBuf> {
    std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .collect()
}

/// Queue `paths` for the first window, or — once startup is done — return
/// them for the caller to open now.
pub fn queue(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut state = STATE.lock().unwrap();
    if state.ready {
        paths
    } else {
        state.pending.extend(paths);
        Vec::new()
    }
}

/// The first window's drain, after session restore: everything queued so
/// far. Marks startup done, so later calls return nothing.
pub fn take_startup() -> Vec<PathBuf> {
    let mut state = STATE.lock().unwrap();
    state.ready = true;
    std::mem::take(&mut state.pending)
}

/// The files this launch was asked to open, while startup is still running
/// (empty after). Backs Scheme's `(command-line-files)`.
pub fn startup_files() -> Vec<String> {
    let state = STATE.lock().unwrap();
    state
        .pending
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// A `file://` URL from a macOS open event → its local path. Other schemes
/// (a future `macros://` handler, say) aren't files and yield `None`.
pub fn path_from_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // `file://localhost/x` and `file:///x` both name `/x`.
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(crate::util::percent_decode_strict(rest)?))
}

#[cfg(test)]
mod tests {
    use super::path_from_file_url;
    use std::path::PathBuf;

    #[test]
    fn file_urls_decode_to_paths() {
        assert_eq!(
            path_from_file_url("file:///Users/me/My%20Notes/caf%C3%A9.md"),
            Some(PathBuf::from("/Users/me/My Notes/café.md"))
        );
        assert_eq!(
            path_from_file_url("file://localhost/tmp/a.csv"),
            Some(PathBuf::from("/tmp/a.csv"))
        );
        assert_eq!(path_from_file_url("https://example.com/a.rs"), None);
        assert_eq!(path_from_file_url("file:///bad%zz"), None);
    }
}
