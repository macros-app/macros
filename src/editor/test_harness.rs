//! Shared test harnesses for `src/editor/*_tests.rs`.
//!
//! Centralizes gpui + Scheme startup, settling, key dispatch, temp directories,
//! and common buffer/grid accessors so individual test suites stay focused on
//! behavior.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{Entity, Keystroke, TestAppContext, VisualTestContext};

use super::grid::SHEET;
use super::mcp::parse_keys;
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyStyle {
    Emacs,
    Evil,
    Helix,
}

impl KeyStyle {
    pub(super) fn from_str(mode: &str) -> Self {
        match mode {
            "emacs" => Self::Emacs,
            "evil" => Self::Evil,
            "helix" => Self::Helix,
            other => panic!("unknown key style: {other}"),
        }
    }
}

/// Scratch directory removed on drop. Keep the binding alive (e.g. `_dir`) for
/// the duration of any test whose files must remain on disk.
pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "macros-{prefix}-{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(super) fn write_file(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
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

/// A file inside a [`TempDir`] whose directory is removed on drop.
pub(super) struct TempFile {
    _dir: TempDir,
    path: PathBuf,
}

impl TempFile {
    pub(super) fn new(prefix: &str, name: &str, bytes: impl AsRef<[u8]>) -> Self {
        let dir = TempDir::new(prefix);
        let path = dir.write_file(name, bytes);
        Self { _dir: dir, path }
    }

    pub(super) fn to_path_buf(&self) -> PathBuf {
        self.path.clone()
    }

    pub(super) fn as_path(&self) -> &Path {
        &self.path
    }
}

impl Deref for TempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

pub(super) fn boot_startup(e: &mut Editor, style: KeyStyle, cx: &mut Context<Editor>) {
    for src in crate::runtime::startup_scripts() {
        e.run_script_blocking(src, cx);
    }
    match style {
        KeyStyle::Emacs => {}
        KeyStyle::Evil => e.run_script_blocking("(evil-mode)", cx),
        KeyStyle::Helix => e.run_script_blocking("(helix-mode)", cx),
    }
    e.mark_config_loaded(cx);
    if style != KeyStyle::Emacs {
        e.evil = EvilState::Normal;
    }
}

pub(super) fn is_surface_action_key(k: &str) -> bool {
    matches!(
        k,
        "enter"
            | "tab"
            | "up"
            | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "backspace"
            | "delete"
    )
}

pub(super) fn parse_keystroke(k: &str) -> Keystroke {
    if k.chars().count() == 1 {
        super::ex::token_keystroke(k).expect("printable key")
    } else {
        Keystroke::parse(k).expect("keystroke")
    }
}

// --- windowed editors ---------------------------------------------------------

pub(super) fn window_setup<'a>(
    cx: &'a mut TestAppContext,
    style: KeyStyle,
    name: &str,
    path: Option<PathBuf>,
    text: &str,
    parse_full: bool,
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    test_context(cx);
    cx.update(|cx| cx.bind_keys(super::key_bindings()));
    let (editor, vcx) = cx.add_window_view(|_, cx| Editor::new(cx));
    editor.update(vcx, |e, cx| {
        boot_startup(e, style, cx);
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document(name.into(), path, text));
        if parse_full {
            e.parse_full();
        }
        if style != KeyStyle::Emacs {
            e.evil = EvilState::Normal;
        }
    });
    let focus = editor.read_with(vcx, |e, _| e.focus_handle.clone());
    vcx.update(|window, cx| window.focus(&focus, cx));
    window_settle(&editor, vcx);
    (editor, vcx)
}

pub(super) fn window_editor<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    window_setup(cx, KeyStyle::Emacs, "test.txt", None, text, false)
}

pub(super) fn window_editor_with<'a>(
    cx: &'a mut TestAppContext,
    style: KeyStyle,
    text: &str,
) -> (Entity<Editor>, &'a mut VisualTestContext) {
    window_setup(cx, style, "test.txt", None, text, false)
}

pub(super) fn window_settle(editor: &Entity<Editor>, vcx: &mut VisualTestContext) {
    for _ in 0..8 {
        vcx.run_until_parked();
        editor.read_with(vcx, |e, _| {
            let _ = e.script.eval("0");
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }
}

pub(super) fn window_press(editor: &Entity<Editor>, vcx: &mut VisualTestContext, seq: &str) {
    for ks in parse_keys(seq).expect("valid keys") {
        vcx.update(|window, cx| {
            window.dispatch_keystroke(ks, cx);
        });
        window_settle(editor, vcx);
    }
}

pub(super) fn window_text(editor: &Entity<Editor>, vcx: &mut VisualTestContext) -> String {
    editor.read_with(vcx, |e, _| e.active.buffer.full_text())
}

pub(super) fn window_point(editor: &Entity<Editor>, vcx: &mut VisualTestContext) -> usize {
    editor.read_with(vcx, |e, _| e.point())
}

pub(super) fn window_status(editor: &Entity<Editor>, vcx: &mut VisualTestContext) -> String {
    editor.read_with(vcx, |e, _| e.status.to_string())
}

// --- headless editors ---------------------------------------------------------

pub(super) fn headless_settle(editor: &Entity<Editor>, cx: &mut TestAppContext, rounds: usize) {
    for _ in 0..rounds {
        cx.run_until_parked();
        editor.read_with(cx, |e, _| {
            let _ = e.script.eval("0");
        });
        cx.run_until_parked();
    }
}

pub(super) fn headless_scratch(cx: &mut TestAppContext, prefix: &str) -> (Entity<Editor>, TempDir) {
    test_context(cx);
    let dir = TempDir::new(prefix);
    let editor = cx.new(Editor::new);
    editor.update(cx, |e, cx| {
        boot_startup(e, KeyStyle::Emacs, cx);
    });
    headless_settle(&editor, cx, 6);
    (editor, dir)
}

pub(super) fn headless_editor(
    cx: &mut TestAppContext,
    style: KeyStyle,
    text: &str,
) -> Entity<Editor> {
    test_context(cx);
    let editor = cx.new(Editor::new);
    editor.update(cx, |e, cx| {
        boot_startup(e, style, cx);
        let current = e.snapshot_active();
        e.inactive.push(current);
        e.install_active(make_document("test.txt".into(), None, text));
        if style != KeyStyle::Emacs {
            e.evil = EvilState::Normal;
        }
    });
    headless_settle(&editor, cx, 12);
    editor
}

pub(super) fn headless_keys(editor: &Entity<Editor>, cx: &mut TestAppContext, seq: &str) {
    for k in seq.split(' ').filter(|k| !k.is_empty()) {
        let k = if k == "SPC" { " " } else { k };
        let ks = parse_keystroke(k);
        editor.update(cx, |e, cx| {
            let capturing = e.vim.capture.is_some() || e.read_char_pending.is_some();
            if e.evil == EvilState::Insert
                && !capturing
                && !ks.modifiers.control
                && k.chars().count() == 1
            {
                e.type_text(None, k, cx);
            } else {
                e.dispatch_keystroke(&ks, cx);
            }
        });
        headless_settle(editor, cx, 12);
    }
}

pub(super) fn headless_text(editor: &Entity<Editor>, cx: &mut TestAppContext) -> String {
    editor.read_with(cx, |e, _| e.active.buffer.full_text())
}

pub(super) fn headless_visit(editor: &Entity<Editor>, cx: &mut TestAppContext, path: &Path) {
    editor.update(cx, |e, cx| e.find_file(&path.to_string_lossy(), cx));
    headless_settle(editor, cx, 6);
    editor.read_with(cx, |e, _| assert_eq!(e.active.path.as_deref(), Some(path)));
}

pub(super) fn headless_append(editor: &Entity<Editor>, cx: &mut TestAppContext, text: &str) {
    editor.update(cx, |e, _| {
        let end = e.active.buffer.len();
        e.edit(end..end, text);
    });
}

pub(super) fn headless_run_script(editor: &Entity<Editor>, cx: &mut TestAppContext, src: &str) {
    editor.update(cx, |e, cx| {
        e.publish_point();
        e.run_script_blocking(src, cx);
    });
    headless_settle(editor, cx, 12);
}

pub(super) fn headless_scheme(editor: &Entity<Editor>, cx: &mut TestAppContext, src: &str) {
    editor.update(cx, |e, _| {
        e.publish_point();
        e.script.dispatch(src, false);
    });
    headless_settle(editor, cx, 6);
}

pub(super) fn headless_eval(editor: &Entity<Editor>, cx: &mut TestAppContext, src: &str) -> String {
    editor.update(cx, |e, _| e.publish_point());
    editor.read_with(cx, |e, _| match e.script.eval(src) {
        Ok(v) => v.value.unwrap_or_default(),
        Err(err) => format!("ERR: {err:?}"),
    })
}

pub(super) fn headless_messages(editor: &Entity<Editor>, cx: &mut TestAppContext) -> String {
    editor.read_with(cx, |e, _| e.messages.join(" | "))
}

pub(super) fn headless_clear_messages(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    editor.update(cx, |e, _| e.messages.clear());
}

pub(super) fn headless_submit(editor: &Entity<Editor>, cx: &mut TestAppContext, input: &str) {
    editor.update(cx, |e, cx| {
        let mb = e.minibuffer.as_mut().expect("a minibuffer read");
        mb.input = input.to_string();
        mb.cursor = input.len();
        e.mb_submit(cx);
    });
    headless_settle(editor, cx, 6);
}

// --- grid helpers -------------------------------------------------------------

pub(super) fn grid_setup(
    cx: &mut TestAppContext,
    prefix: &str,
    csv: &str,
    style: KeyStyle,
) -> (Entity<Editor>, TempFile) {
    test_context(cx);
    let file = TempFile::new(prefix, "data.csv", csv);
    let editor = cx.new(Editor::new);
    let p = file.to_path_buf();
    editor.update(cx, |e, cx| {
        for src in crate::runtime::startup_scripts() {
            e.run_script_blocking(src, cx);
        }
        if style != KeyStyle::Emacs {
            e.run_script_blocking("(evil-mode)", cx);
        }
        e.mark_config_loaded(cx);
        if style != KeyStyle::Emacs {
            e.evil = EvilState::Normal;
        }
        e.open_grid("data.csv".into(), p.clone(), std::fs::read(&p).unwrap(), cx);
        if style == KeyStyle::Helix {
            e.run_script_blocking("(helix-mode)", cx);
        }
    });
    headless_settle(&editor, cx, 6);
    if style == KeyStyle::Helix {
        assert!(editor.read_with(cx, |e, _| e.modal_helix));
    }
    (editor, file)
}

pub(super) fn window_grid<'a>(
    cx: &'a mut TestAppContext,
    prefix: &str,
    csv: &str,
) -> (Entity<Editor>, &'a mut VisualTestContext, TempFile) {
    test_context(cx);
    let file = TempFile::new(prefix, "data.csv", csv);
    let p = file.to_path_buf();
    let (editor, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));
    editor.update(vcx, |e, cx| {
        boot_startup(e, KeyStyle::Emacs, cx);
        e.open_grid("data.csv".into(), p.clone(), std::fs::read(&p).unwrap(), cx);
    });
    vcx.run_until_parked();
    (editor, vcx, file)
}

pub(super) fn grid_keys(editor: &Entity<Editor>, cx: &mut TestAppContext, seq: &str) {
    for k in seq.split(' ').filter(|k| !k.is_empty()) {
        editor.update(cx, |e, cx| {
            if is_surface_action_key(k) {
                if !e.grid_action_key(k, cx) {
                    panic!("grid did not take action key {k}");
                }
            } else {
                let ks = parse_keystroke(k);
                e.dispatch_keystroke(&ks, cx);
            }
        });
        headless_settle(editor, cx, 6);
    }
}

pub(super) fn grid_cell(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> String {
    editor.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().cell(r, c).to_string()
    })
}

pub(super) fn grid_stored(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> String {
    editor.read_with(cx, |e, _| {
        e.active
            .grid
            .as_ref()
            .unwrap()
            .wb
            .cell(SHEET, r, c)
            .to_string()
    })
}

pub(super) fn grid_is_formula(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    r: usize,
    c: usize,
) -> bool {
    editor.read_with(cx, |e, _| {
        e.active.grid.as_ref().unwrap().is_formula_at(r, c)
    })
}

pub(super) fn grid_cursor(editor: &Entity<Editor>, cx: &mut TestAppContext) -> (usize, usize) {
    editor.read_with(cx, |e, _| e.active.grid.as_ref().unwrap().view.cursor)
}

pub(super) fn grid_column(
    editor: &Entity<Editor>,
    cx: &mut TestAppContext,
    c: usize,
) -> Vec<String> {
    editor.read_with(cx, |e, _| {
        let g = e.active.grid.as_ref().unwrap();
        (0..g.used().0).map(|r| g.cell(r, c).to_string()).collect()
    })
}

pub(super) fn grid_save(editor: &Entity<Editor>, cx: &mut TestAppContext) {
    editor.update(cx, |e, cx| e.apply_command(EditorCommand::SaveBuffer, cx));
    headless_settle(editor, cx, 6);
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
