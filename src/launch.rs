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
    multiplexer_attach: Option<String>,
    /// Optional `--multiplexer-name <hostname>` CLI override.
    multiplexer_name: Option<String>,
    /// Optional `--multiplexer-ephemeral` CLI override.
    multiplexer_ephemeral: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    pending: Vec::new(),
    ready: false,
    multiplexer_attach: None,
    multiplexer_name: None,
    multiplexer_ephemeral: false,
});

/// Record multiplexer CLI flags parsed at launch (`--attach`, `--multiplexer-name`, `--multiplexer-ephemeral`).
pub fn set_multiplexer_cli(
    attach: Option<String>,
    multiplexer_name: Option<String>,
    ephemeral: bool,
) {
    let mut state = STATE.lock().unwrap();
    state.multiplexer_attach = attach;
    state.multiplexer_name = multiplexer_name;
    state.multiplexer_ephemeral = ephemeral;
}

/// Drain the startup `--attach` target for the first window (if any).
pub fn take_multiplexer_attach() -> Option<String> {
    STATE.lock().unwrap().multiplexer_attach.take()
}

/// True while startup is still launching an explicit `--attach` session (tells
/// `session.scm` not to restore or overwrite the saved local desktop).
pub fn is_multiplexer_attach_launch() -> bool {
    STATE.lock().unwrap().multiplexer_attach.is_some()
}

/// CLI `--multiplexer-name` override, if provided.
pub fn multiplexer_name_override() -> Option<String> {
    STATE.lock().unwrap().multiplexer_name.clone()
}

/// CLI `--multiplexer-ephemeral` override.
pub fn multiplexer_ephemeral_override() -> bool {
    STATE.lock().unwrap().multiplexer_ephemeral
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

    /// The extensions in assets/file-types.txt — what Macros registers with the
    /// OS as an "Open With" handler.
    fn os_file_types() -> Vec<&'static str> {
        include_str!("../assets/file-types.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    }

    /// wix/file-types.wxi for `exts`: an OpenWithProgids entry (the per-type
    /// "Open with" list) and a SupportedTypes entry (Macros' own list) each.
    /// Windows reads only the value names; the data is ignored.
    fn render_wix_file_types(exts: &[&str]) -> String {
        let mut out = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
             <!-- GENERATED from assets/file-types.txt — do not edit. Regenerate with\n     \
             UPDATE_FILE_TYPES=1 cargo test os_file_associations -->\n\
             <Include xmlns=\"http://wixtoolset.org/schemas/v4/wxs\">\n",
        );
        for ext in exts {
            out.push_str(&format!(
                "  <RegistryValue Root=\"HKLM\" Key=\"Software\\Classes\\.{ext}\\OpenWithProgids\" \
                 Name=\"Macros.File\" Type=\"string\" Value=\"Macros.File\" />\n\
                 \x20 <RegistryValue Root=\"HKLM\" \
                 Key=\"Software\\Classes\\Applications\\macros.exe\\SupportedTypes\" \
                 Name=\".{ext}\" Type=\"string\" Value=\".{ext}\" />\n"
            ));
        }
        out.push_str("</Include>\n");
        out
    }

    /// Guard: the OS "Open With" registrations (assets/file-types.txt) cover
    /// every bundled grammar's extensions and the grid's file types, and the
    /// generated Windows include is current. Set UPDATE_FILE_TYPES=1 to rewrite
    /// wix/file-types.wxi after editing the list.
    #[test]
    fn os_file_associations_cover_bundled_languages() {
        let listed = os_file_types();
        let mut seen = std::collections::HashSet::new();
        for ext in &listed {
            assert_eq!(
                *ext,
                ext.to_ascii_lowercase(),
                "file-types.txt: lower case only"
            );
            assert!(seen.insert(*ext), "file-types.txt: {ext} listed twice");
        }
        // The grid's default `grid-extensions` (src/editor/grid.rs).
        let grid = ["csv", "tsv", "tab", "psv", "xlsx"];
        for (id, extensions) in highlights::bundled_extensions() {
            for ext in extensions {
                let ext = ext.to_ascii_lowercase();
                assert!(
                    listed.contains(&ext.as_str()),
                    "{id}: .{ext} missing from assets/file-types.txt"
                );
            }
        }
        for ext in grid {
            assert!(
                listed.contains(&ext),
                "grid: .{ext} missing from assets/file-types.txt"
            );
        }

        let wxi = render_wix_file_types(&listed);
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/wix/file-types.wxi");
        if std::env::var_os("UPDATE_FILE_TYPES").is_some() {
            std::fs::write(path, &wxi).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(path).unwrap_or_default(),
            wxi,
            "wix/file-types.wxi is stale; run UPDATE_FILE_TYPES=1 cargo test os_file_associations"
        );
    }
}
