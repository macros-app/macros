//! Buffer list, file I/O, save/kill, and FS watching for [`Editor`], extracted from the editor module for size.
//! These methods extend the same `Editor` type via an additional
//! `impl` block; cross-module entry points are `pub(super)`.

use std::path::{Path, PathBuf};

use gpui::Context;

mod save;
mod special;

#[cfg(test)]
pub(in crate::editor) use save::apply_save_hygiene_text;

use super::*;

/// The longest the UI thread waits on a Scheme call it must block on
/// (`before-save-hook`, Org fontify) before interrupting it. Generous enough
/// for a formatter shelling out; short of the editor looking hung for good.
const SYNC_HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Returns `true` when `name` looks like a special buffer (`*scratch*`,
/// `*Messages*`, or a remote `host:*magit*`) — i.e. the unprefixed name starts
/// and ends with `*`.
fn is_special_buffer_name(name: &str) -> bool {
    let bare = name.split_once(':').map_or(name, |(_, r)| r);
    bare.starts_with('*') && bare.ends_with('*') && bare.len() > 1
}

/// Returns `true` when `doc` is a local or remote terminal buffer (whose name
/// may be auto-generated like `zsh · cargo test` rather than `*terminal*`).
pub(in crate::editor) fn is_terminal_doc(doc: &Document) -> bool {
    doc.special.as_deref() == Some("term")
        || doc.modes.major() == "term"
        || doc
            .remote
            .as_deref()
            .is_some_and(|r| r.kind == crate::multiplexer::BufferKind::Terminal)
}

/// Does killing `doc` need a confirm? Emacs semantics: only a FILE-VISITING
/// buffer guards unsaved changes — a scratch-like buffer (*scratch*, a
/// package's query pane) or terminal has nowhere to save to, so killing it just
/// discards. A modified grid counts even without a file (a workbook's sheet, an
/// imported table): killing it loses the edits.
pub(in crate::editor) fn doc_needs_kill_confirm(doc: &Document) -> bool {
    if is_terminal_doc(doc) {
        return false;
    }
    doc.modified
        && (doc.path.is_some()
            || doc.grid.is_some()
            || (doc.remote.is_some() && !is_special_buffer_name(&doc.name)))
}

/// What an `edit-file-text` read was based on.
#[derive(Debug)]
pub(super) enum FileEditBase {
    /// The text of the buffer visiting the file, at this edit tick.
    Buffer { name: String, tick: u64 },
    /// The file itself, as stamped before reading (`None`: it didn't exist).
    File(Option<crate::save::DiskStamp>),
}

/// An `edit-file-text` read awaiting its `set-file-text`.
#[derive(Debug)]
pub(super) struct FileEdit {
    callback: String,
    base: FileEditBase,
    attempt: u8,
}

#[cfg(test)]
impl FileEdit {
    /// Point a recorded read at a different callback (for tests that answer
    /// it by hand).
    pub(super) fn set_callback_for_test(&mut self, callback: &str) {
        self.callback = callback.to_string();
    }
}

/// The span where `old` and `new` differ, as `(start, old_end, new_end)`: the
/// longest common prefix and suffix (not overlapping, on char boundaries) are
/// left out, so `old[start..old_end]` → `new[start..new_end]` is the change.
fn differing_span(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let max_suffix = (old.len() - start).min(new.len() - start);
    let mut suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (start, old.len() - suffix, new.len() - suffix)
}

/// Why a save skipped `name`: its file changed on disk since it was read.
pub(super) fn changed_on_disk_failure(name: &str) -> String {
    format!("{name}: changed on disk since it was read — C-x C-s to save over it, or revert")
}

/// Whether `doc` visits the file `identity` (a [`file_identity`]).
pub(super) fn visits_identity(doc: &Document, identity: &Path) -> bool {
    doc.path
        .as_deref()
        .is_some_and(|p| file_identity(p) == identity)
}

/// The identity of the file at `path` for "is it already open?" checks: the
/// canonical path (symlinks, `.`/`..`, and relative spellings resolved). A file
/// that doesn't exist yet canonicalizes its directory and keeps its name; a
/// relative path resolves against the process cwd (the editor never `chdir`s).
pub(super) fn file_identity(path: &Path) -> PathBuf {
    // A remote file's identity is its normalized spelling (never resolved
    // against the local filesystem).
    if let Some(remote) = crate::remote::canonical(path) {
        return remote;
    }
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = || std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => std::fs::canonicalize(dir)
            .map(|dir| dir.join(name))
            .unwrap_or_else(|_| absolute()),
        _ => absolute(),
    }
}

impl Editor {
    /// Names of all open buffers (active first).
    pub(super) fn buffer_names(&self) -> Vec<String> {
        self.docs().map(|d| d.name.clone()).collect()
    }

    /// Publish the buffer list to Scheme (for `(buffer-names)`), plus the
    /// name → absolute path map for file-visiting buffers (`buffer-file-name-of`),
    /// workspace tab groups (`(tab-groups)`), and notify `buffer-list-update-hook`
    /// listeners.
    pub(super) fn sync_buffers(&mut self) {
        self.script.set_buffer_names(self.buffer_names());
        let abs = |p: &Path| -> String {
            if p.is_absolute() || crate::remote::is_remote(p) {
                p.to_string_lossy().into_owned()
            } else {
                // Resolve against the startup cwd (the editor never `chdir`s),
                // avoiding a `current_dir` syscall — see `process_cwd`'s doc.
                Path::new(&self.process_cwd)
                    .join(p)
                    .to_string_lossy()
                    .into_owned()
            }
        };
        let paths = self
            .docs()
            .filter_map(|d| Some((d.name.clone(), abs(d.path.as_deref()?))))
            .collect();
        self.script.set_buffer_paths(paths);
        self.sync_tab_groups();
        self.run_hook("buffer-list-update-hook");
    }

    /// Publish the current workspace tab groups to Scheme without firing
    /// `buffer-list-update-hook`, and notify connected multiplexer clients if
    /// the host's workspace tab groups changed.
    pub(super) fn sync_tab_groups(&self) {
        self.script.set_tab_groups(self.tab_group_snapshots());
        self.multiplexer_host_on_tab_groups_changed();
    }

    pub fn buffer_name(&self) -> &str {
        &self.active.name
    }

    /// Snapshot the active buffer's state into a [`Document`], leaving a blank
    /// placeholder behind (the caller installs another document next).
    pub(super) fn snapshot_active(&mut self) -> Document {
        // Flush any pending full-sync change while this buffer is still active —
        // after the swap below `self.active` is a different document.
        self.flush_lsp_fullsync();
        std::mem::replace(
            &mut self.active,
            blank_document(String::new(), None, "", ModeStack::default()),
        )
    }

    /// The index of the inactive document [`render_redirect`](Self::render_redirect)
    /// names. Resolved by name on every use, so reshuffling `inactive` (a
    /// remove/retain/insert shifts every later index) can never make it address
    /// the wrong document; `None` when no redirect is set or that buffer is no
    /// longer inactive.
    pub(super) fn redirect_index(&self) -> Option<usize> {
        self.render_redirect
            .as_deref()
            .and_then(|name| self.inactive_index(name))
    }

    /// End [`render_redirect`](Self::render_redirect) if it names `name` — the
    /// buffer just became active or was killed, so decorations target the
    /// active buffer from now on (right when it was just activated), and a
    /// later buffer that reuses the name never inherits the redirect.
    fn end_redirect_to(&mut self, name: &str) {
        if self.render_redirect.as_deref() == Some(name) {
            self.render_redirect = None;
        }
    }

    pub(super) fn install_active(&mut self, doc: Document) {
        let left = std::mem::replace(&mut self.active, doc).name;
        if self.blink.window_active {
            self.active.has_unread_completion = false;
            self.active.banner_sent_since_focus = false;
            if let Some(tid) = self.active_terminal_id()
                && let Some(t) = self.terminals.get_mut(&tid)
            {
                t.reset_wire_notification_latch();
            }
        }
        // A keyboard selection belongs to the buffer just left.
        self.special_select_drop();
        if self.render_redirect.as_deref() == Some(self.active.name.as_str()) {
            self.render_redirect = None; // see `end_redirect_to`
        }
        // Markers are positions in the previous buffer; drop them on a switch
        // (buffer-bound ones — point registers — park until it is back).
        self.script.switch_markers(&left, &self.active.name);
        // Secondary selections / snippet fields are marker-backed, so they're
        // gone with the markers — forget their (now dangling) head+anchor pairs
        // and any avy hints.
        self.extra_cursors.clear();
        self.snippet_fields.clear();
        self.avy_hints.clear();
        // Everything else that pins a RAW byte range in the buffer we just left
        // goes too. These are re-armed per command in the normal flow, but a
        // switch can land between the arm and the use — click into another
        // pane right after `C-y`, then press `M-y`, and `yank_pop` would splice
        // the old buffer's range into the new one (a panic outright when the
        // new buffer is shorter). Same for a completion popup left open when a
        // hook or process output surfaces a different buffer.
        self.last_yank = None;
        self.last_was_yank = false;
        self.vim.sub_confirm = None;
        self.completion_popup = None;
        self.completion_popup_hit = None;
        self.completion_range = None;
        self.completion_auto_pending = false;
        // The selected window now shows this buffer (Emacs: switching the active
        // buffer changes what the selected window displays).
        let active = self.active.name.clone();
        let selected = self.selected_pane;
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == selected) {
            pane.show_buffer(active);
        }
        // Invalidate the layout cache; it's recomputed on the next paint.
        self.lines.clear();
        self.last_bounds = None;
        // Any buffer switch/create/kill flows through here — keep Scheme's view
        // of the buffer list current.
        self.sync_buffers();
        // An in-flight completion was for the buffer we just left; its answer
        // must not pop up (with that buffer's byte range) in this one.
        for server in self.servers.values_mut() {
            if let Some(pending) = server.pending_completion.take() {
                server.client.cancel(pending.id);
            }
        }
        // A buffer shown again after its server (re)started — or after it was
        // closed in it — needs a fresh `didOpen` (no-op when already open).
        if let Some(language) = self.active_language()
            && self.servers.contains_key(&language)
        {
            self.lsp_open_active(&language);
        }
    }

    /// Make the buffer `name` active, snapshotting the current one.
    ///
    /// `deliberate` marks a user-initiated switch (C-x b, find-file reuse, an
    /// LSP jump) as opposed to an incidental activation (pane-focus dance,
    /// process-output surfacing). Both fire `buffer-switch-hook`; only a
    /// deliberate switch also fires `buffer-select-hook` — see [`switch_hooks`].
    pub(super) fn activate(&mut self, index: usize, deliberate: bool, cx: &mut Context<Self>) {
        let target = self.inactive.remove(index);
        self.switch_to_doc(target);
        self.after_activation(deliberate, cx);
    }

    /// The common tail of every way a buffer becomes active: parse it, bring
    /// point into view, run its mode hooks (once) and the switch hooks.
    pub(super) fn after_activation(&mut self, deliberate: bool, cx: &mut Context<Self>) {
        self.parse_full();
        self.ensure_cursor_visible();
        self.push_init_minors();
        self.run_mode_hooks_once(cx);
        self.switch_hooks(deliberate);
        self.sync_terminal_focus();
        cx.notify();
    }

    /// `:init-value` minor modes come on in a buffer's FIRST activation — but
    /// per-mode (Emacs's `:init-value` is a `defvar-local` GLOBAL DEFAULT, i.e.
    /// retroactive to buffers that never applied its init), so a mode
    /// registered LATE still reaches buffers that were activated before it
    /// loaded. The per-mode mark also means an explicit toggle sticks —
    /// `set_minor_mode` marks too, so even a disable in a buffer that never
    /// applied the mode's init survives the first push (no re-push per
    /// switch). Also run at startup for the initial buffer,
    /// which is never "activated".
    pub(crate) fn push_init_minors(&mut self) {
        for (name, lighter) in self.mode_registry.init_minors() {
            // `insert` returns true only on FIRST insertion — that IS the
            // per-mode mark.
            if self.active.init_minors_done.insert(name.clone()) && !self.active.modes.minor(&name)
            {
                self.active.modes.push(Mode {
                    name: name.clone(),
                    language: None,
                    minor: true,
                    lighter,
                });
                self.fire_mode_hooks(&[name]);
            }
        }
    }

    /// Fire the buffer-change hooks after the active buffer was replaced.
    ///
    /// Re-activating an existing buffer never fires `find-file-hook`, so
    /// anything tracking "which buffer is the user in" needs its own signal.
    /// `buffer-switch-hook` fires on EVERY activation (bookkeeping: spell,
    /// perspective resume files); `buffer-select-hook` fires only on a
    /// DELIBERATE switch, so the perspectives title bar can follow the user
    /// into another project without incidental pane-focus activations
    /// hijacking it. Both are free when nothing is registered.
    pub(super) fn switch_hooks(&mut self, deliberate: bool) {
        self.run_hook("buffer-switch-hook");
        if deliberate {
            self.run_hook("buffer-select-hook");
        }
    }

    /// `C-x <right>`: cycle forward through buffers in the current tab group
    /// (avoiding pulling buffers that belong to another tab group or host into
    /// this pane). If every other buffer on this host belongs to another tab
    /// group, shift to the next tab group on this host instead.
    pub(super) fn next_buffer(&mut self, cx: &mut Context<Self>) {
        let cur_host = self.active_workspace_host().remote_alias();
        let same_host =
            |d: &Document| d.remote.as_deref().map(|r| r.host_alias.as_str()) == cur_host;
        if let Some(idx) = self
            .inactive
            .iter()
            .position(|d| same_host(d) && self.find_buffer_in_other_tab_group(&d.name).is_none())
        {
            let target = self.inactive.remove(idx);
            self.cycle_to(target, true, cx);
            return;
        }
        let same_host_tabs: Vec<u64> = self.same_host_workspace_tab_ids();
        if same_host_tabs.len() > 1 {
            let active_id = self.workspace_tabs[self.active_workspace_idx].id;
            let pos = same_host_tabs
                .iter()
                .position(|&id| id == active_id)
                .unwrap_or(0);
            let id = same_host_tabs[(pos + 1) % same_host_tabs.len()];
            self.switch_workspace_tab(id, cx);
            let name = self.active.name.clone();
            self.echo(name, cx);
            return;
        }
        if let Some(idx) = self.inactive.iter().position(same_host) {
            let target = self.inactive.remove(idx);
            self.cycle_to(target, true, cx);
        } else {
            self.echo("No other buffer", cx);
        }
    }

    /// `C-x <left>`: cycle backward — the exact inverse of `next-buffer`,
    /// staying within the current tab group and host unless only other tab
    /// groups on this host have buffers.
    pub(super) fn previous_buffer(&mut self, cx: &mut Context<Self>) {
        let cur_host = self.active_workspace_host().remote_alias();
        let same_host =
            |d: &Document| d.remote.as_deref().map(|r| r.host_alias.as_str()) == cur_host;
        if let Some(idx) = self
            .inactive
            .iter()
            .rposition(|d| same_host(d) && self.find_buffer_in_other_tab_group(&d.name).is_none())
        {
            let target = self.inactive.remove(idx);
            self.cycle_to(target, false, cx);
            return;
        }
        let same_host_tabs: Vec<u64> = self.same_host_workspace_tab_ids();
        if same_host_tabs.len() > 1 {
            let active_id = self.workspace_tabs[self.active_workspace_idx].id;
            let pos = same_host_tabs
                .iter()
                .position(|&id| id == active_id)
                .unwrap_or(0);
            let len = same_host_tabs.len();
            let id = same_host_tabs[(pos + len - 1) % len];
            self.switch_workspace_tab(id, cx);
            let name = self.active.name.clone();
            self.echo(name, cx);
            return;
        }
        if let Some(idx) = self.inactive.iter().rposition(same_host) {
            let target = self.inactive.remove(idx);
            self.cycle_to(target, false, cx);
        } else {
            self.echo("No other buffer", cx);
        }
    }

    pub(super) fn cycle_to(
        &mut self,
        target: Document,
        current_to_back: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.snapshot_active();
        if current_to_back {
            self.inactive.push(current);
        } else {
            self.inactive.insert(0, current);
        }
        self.install_active(target);
        self.after_activation(true, cx); // C-x <arrow> cycling is a deliberate switch
        let name = self.active.name.clone();
        self.echo(name, cx);
    }

    /// `C-x C-f`: visit a file, reusing its buffer if already open.
    ///
    /// "Already open" compares canonical paths ([`file_identity`]), so
    /// `./src/main.rs`, an absolute spelling, and a symlink to it all reuse one
    /// buffer, and a visit while the same file's read is still in flight is
    /// dropped rather than racing to create a second buffer.
    /// Like [`Self::find_file`], but opens an already-visiting file in the
    /// currently selected pane rather than shifting to another tab group
    /// (used by `find-file-other-window`, `C-x 4 f`).
    pub(super) fn find_file_in_current_pane(&mut self, input: &str, cx: &mut Context<Self>) {
        let target = self
            .active_workspace_host()
            .is_local()
            .then(|| {
                self.active_tab_group_id()
                    .map(|id| (id, self.selected_pane))
            })
            .flatten();
        self.find_file_ex(input, false, target, cx);
    }

    /// Like [`Self::find_file_in_current_pane`], pinning any asynchronous read
    /// completion to `target = (tab_group_id, pane_id)` so a background tab
    /// group open never lands in whichever tab group is active when I/O ends.
    pub(super) fn find_file_in_target_pane(
        &mut self,
        input: &str,
        target: Option<(u64, usize)>,
        cx: &mut Context<Self>,
    ) {
        self.find_file_ex(input, false, target, cx);
    }

    pub(super) fn find_file(&mut self, input: &str, cx: &mut Context<Self>) {
        self.find_file_ex(input, true, None, cx);
    }

    fn find_file_ex(
        &mut self,
        input: &str,
        shift_tab_group: bool,
        async_target: Option<(u64, usize)>,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(expand_path(input.trim()));
        if path.as_os_str().is_empty() {
            return;
        }
        let path = crate::remote::canonical(&path).unwrap_or(path);
        let identity = file_identity(&path);
        if self.switch_to_visiting_ex(&identity, shift_tab_group, cx) {
            return;
        }
        if !self.pending_opens.insert(identity.clone()) {
            return; // the first visit's read will install (and show) it
        }

        let name = path.file_name().map_or_else(
            || input.trim().to_string(),
            |f| f.to_string_lossy().into_owned(),
        );

        // CSV/TSV (by `grid-extensions`) open as a grid; a huge one asks first.
        let as_grid = self.is_grid_path(&path);
        if as_grid && self.grid_guard_large(&path, cx) {
            self.pending_opens.remove(&identity);
            return;
        }
        self.read_and_open_targeted(name, path, identity, as_grid, async_target, cx);
    }

    /// Visit each of `paths` as `C-x C-f` would — the files the OS asked
    /// Macros to open (command line, Finder, "Open with"; see src/launch.rs).
    /// Directories open in dired; the last file ends up as the active buffer.
    pub fn visit_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut last_dir: Option<&PathBuf> = None;
        for path in paths {
            if path.is_dir() {
                last_dir = Some(path);
            } else {
                self.find_file(&path.to_string_lossy(), cx);
            }
        }
        if let Some(dir) = last_dir {
            let dir = format!("{}/", dir.to_string_lossy().trim_end_matches('/'));
            self.publish_point();
            self.script.dispatch_action("dired-in", Some(&dir));
        }
    }

    /// The read half of [`Self::find_file`] (also run after the large-grid
    /// confirm): read the file off the UI thread, then install it as a text
    /// buffer or, when `as_grid`, a grid.
    pub(super) fn read_and_open(
        &mut self,
        name: String,
        path: PathBuf,
        identity: PathBuf,
        as_grid: bool,
        cx: &mut Context<Self>,
    ) {
        self.read_and_open_targeted(name, path, identity, as_grid, None, cx);
    }

    fn read_and_open_targeted(
        &mut self,
        name: String,
        path: PathBuf,
        identity: PathBuf,
        as_grid: bool,
        async_target: Option<(u64, usize)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = crate::remote::parse_path(&path) {
            return self.remote_read_and_open_targeted(
                name,
                path,
                identity,
                remote,
                as_grid,
                async_target,
                cx,
            );
        }
        // Read off the UI thread so opening a large file never freezes the
        // editor; install the buffer back on the foreground when it's ready.
        // Raw bytes: a grid parses them directly (it may not even be UTF-8);
        // a text buffer validates them below.
        let read_path = path.clone();
        let read = cx.background_executor().spawn(async move {
            // Stamp first: a write racing the read then shows as a change.
            let stamp = crate::save::stamp(&read_path);
            (stamp, std::fs::read(&read_path))
        });
        cx.spawn(async move |this, cx| {
            let (stamp, result) = read.await;
            this.update(cx, |editor, cx| {
                editor.pending_opens.remove(&identity);
                // Remember what the new buffer is based on, unless the file
                // is already open (the existing buffer is shown instead, and
                // its own baseline must stand).
                if !editor.is_visiting(&identity) {
                    match &result {
                        Ok(bytes) => crate::save::note_synced(&path, stamp, bytes),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            crate::save::note_synced(&path, None, &[])
                        }
                        Err(_) => {}
                    }
                }
                let as_hex = editor.hex_forced.remove(&identity);
                let as_prose = editor.prose_forced.remove(&identity);
                let install = move |editor: &mut Editor, cx: &mut Context<Editor>| {
                    let result = match result {
                        Ok(bytes) if as_hex => {
                            editor.open_hex(name, path, bytes, cx);
                            return;
                        }
                        Ok(bytes) if as_grid => {
                            editor.open_grid(name, path, bytes, cx);
                            return;
                        }
                        // A binary file (not UTF-8, or NULs up front): a hex
                        // buffer rather than an error.
                        Ok(bytes) => match String::from_utf8(bytes) {
                            Ok(text) if !crate::hexview::has_leading_nul(text.as_bytes()) => {
                                Ok(text)
                            }
                            Ok(text) => {
                                editor.open_hex(name, path, text.into_bytes(), cx);
                                return;
                            }
                            Err(e) => {
                                editor.open_hex(name, path, e.into_bytes(), cx);
                                return;
                            }
                        },
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(contents) => {
                            editor.open_file(name, path, contents, cx);
                            if as_prose && editor.active.prose.is_none() {
                                editor.prose_enter(cx);
                            }
                        }
                        // A missing file is the ordinary "visit a new file" flow: an
                        // empty buffer that creates the file on first save.
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound && as_grid => {
                            editor.open_grid(name, path, Vec::new(), cx)
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound && as_hex => {
                            editor.open_hex(name, path, Vec::new(), cx)
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            editor.open_file(name, path, String::new(), cx);
                            if as_prose && editor.active.prose.is_none() {
                                editor.prose_enter(cx);
                            }
                        }
                        // Anything else (permissions, non-UTF-8 data, …) must NOT open
                        // an empty file-visiting buffer — saving that buffer would
                        // truncate the file on disk. Report and leave the editor as-is.
                        Err(err) => editor.echo(format!("Could not open {name}: {err}"), cx),
                    }
                };
                if let Some((tab_group_id, pane_id)) = async_target {
                    editor.with_target_tab_group_and_pane(tab_group_id, pane_id, cx, install);
                } else {
                    install(editor, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// If some buffer already visits the file `identity` (a [`file_identity`]),
    /// show it (shifting to its tab group if open in another tab group) and
    /// return `true`.
    pub(super) fn switch_to_visiting(&mut self, identity: &Path, cx: &mut Context<Self>) -> bool {
        self.switch_to_visiting_ex(identity, !self.suppress_tab_group_shift, cx)
    }

    /// Whether `doc` is an untouched empty `[No Name]` placeholder buffer that
    /// can be discarded when replaced by a real file.
    pub(in crate::editor) fn is_untouched_empty_no_name(doc: &Document) -> bool {
        doc.path.is_none()
            && doc.special.is_none()
            && doc.remote.is_none()
            && !doc.modified
            && doc.buffer.len() == 0
            && (doc.name == "[No Name]" || doc.name.starts_with("[No Name]<"))
    }

    /// Drop an untouched empty `[No Name]` buffer left behind in `inactive`
    /// after replacing it with a real file, provided no pane still displays it.
    pub(in crate::editor) fn drop_unused_empty_no_name(&mut self, prev_name: Option<String>) {
        let Some(prev_name) = prev_name else {
            return;
        };
        if self.active.name == prev_name || self.buffer_in_any_other_pane(None, &prev_name) {
            return;
        }
        if let Some(idx) = self.inactive_index(&prev_name)
            && Self::is_untouched_empty_no_name(&self.inactive[idx])
        {
            let removed = self.inactive.remove(idx);
            self.forget_pane_history(&prev_name);
            self.multiplexer_host_on_buffer_removed(removed.id);
            self.sync_buffers();
        }
    }

    /// Clear `show_non_primary` on the active local workspace tab once a
    /// `Primary` buffer becomes active in it.
    pub(in crate::editor) fn clear_non_primary_if_active_primary(&mut self) {
        if self.active_workspace_host().is_local()
            && super::titlebar_menu::doc_tab_tier(&self.active)
                == super::titlebar_menu::BufferTabTier::Primary
        {
            self.workspace_tabs[self.active_workspace_idx].show_non_primary = false;
        }
    }

    fn switch_to_visiting_ex(
        &mut self,
        identity: &Path,
        shift_tab_group: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let visits = |doc: &Document| visits_identity(doc, identity);
        if visits(&self.active) {
            self.clear_pane_ephemeral(self.selected_pane);
            self.clear_non_primary_if_active_primary();
            self.echo(format!("Already in {}", self.active.name), cx);
            return true;
        }
        if let Some(index) = self.inactive.iter().position(visits) {
            let name = self.inactive[index].name.clone();
            let is_local = self.inactive[index].remote.is_none();
            if shift_tab_group && self.switch_to_other_tab_group_for_buffer(&name, true, cx) {
                self.echo(format!("Switched to {}", self.active.name), cx);
                return true;
            }
            if is_local
                && self.active_workspace_host().is_remote()
                && !self.suppress_tab_group_shift
            {
                self.ensure_local_workspace(cx);
                if let Some(pane_id) = self.pane_showing_buffer(&name) {
                    if pane_id != self.selected_pane {
                        self.select_pane(pane_id, cx);
                    }
                    self.clear_non_primary_if_active_primary();
                    self.echo(format!("Switched to {}", self.active.name), cx);
                    return true;
                }
                if self.active.name == name {
                    self.clear_non_primary_if_active_primary();
                    self.echo(format!("Switched to {}", self.active.name), cx);
                    return true;
                }
            }
            let prev_empty =
                Self::is_untouched_empty_no_name(&self.active).then(|| self.active.name.clone());
            if let Some(idx) = self.inactive_index(&name) {
                self.activate(idx, true, cx);
            }
            self.clear_non_primary_if_active_primary();
            self.drop_unused_empty_no_name(prev_empty);
            self.echo(format!("Switched to {}", self.active.name), cx);
            return true;
        }
        false
    }

    /// Whether some buffer already visits the file `identity` (a [`file_identity`]).
    pub(super) fn is_visiting(&self, identity: &Path) -> bool {
        self.docs().any(|doc| visits_identity(doc, identity))
    }

    /// The user's `add-auto-mode` match for `path` (first entry wins; later
    /// registrations shadow earlier ones for the same pattern).
    pub(super) fn auto_mode_for(&self, path: &Path) -> Option<String> {
        let name = path.to_string_lossy();
        self.auto_modes.iter().find_map(|(p, m)| {
            regex::Regex::new(p)
                .ok()
                .is_some_and(|re| re.is_match(&name))
                .then(|| m.clone())
        })
    }

    /// Install a freshly-read file as the active buffer (foreground half of the
    /// async `find_file`, and of LSP's `visit_path`). Re-checks for an existing
    /// buffer on the file — another route may have opened it meanwhile — and
    /// gives the new buffer a unique name (see [`Self::unique_buffer_name`]).
    pub(super) fn open_file(
        &mut self,
        name: String,
        path: PathBuf,
        contents: String,
        cx: &mut Context<Self>,
    ) {
        let goto = super::server::take_server_goto(&path);
        if self.switch_to_visiting(&file_identity(&path), cx) {
            return;
        }
        if self.active_workspace_host().is_remote() && !self.suppress_tab_group_shift {
            self.ensure_local_workspace(cx);
        }
        let name = self.unique_buffer_name(&name, &path);
        // A file we can't write opens read-only, as in Emacs.
        let read_only = path.exists() && !crate::save::writable(&path);
        let prev_empty =
            Self::is_untouched_empty_no_name(&self.active).then(|| self.active.name.clone());
        self.switch_to_doc(make_document(name.clone(), Some(path.clone()), &contents));
        self.active.read_only = read_only;
        self.clear_non_primary_if_active_primary();
        self.drop_unused_empty_no_name(prev_empty);
        self.parse_full();
        self.move_to(0, cx);
        if let Some(goto) = goto {
            self.goto_line_column(goto, cx); // `macros --client +LINE:COL`
        }
        // The user's auto-mode entries beat the built-in extension→language
        // detection and apply BEFORE the mode hooks, so a matching buffer
        // enters its final mode with hooks fired exactly once (no
        // detect-then-override double switch). The entry names the COMMAND
        // (Emacs's `auto-mode-alist` semantics), dispatched via eval-string —
        // NOT a raw SetMajorMode, so derived-mode bodies, bundled-mode
        // grammar wiring and hand-written mode commands all run. The command's
        // SetMajorMode runs the hooks itself; the call below is then a no-op
        // (hooks_ran). Deadline-bounded like `run_mode_hooks_once` (we're on
        // the UI thread; a looping mode command must not hang the editor).
        if let Some(mode) = self.auto_mode_for(&path) {
            // The command reads the NEW buffer (`buffer-file-name`,
            // `current-buffer`, minor-mode state), not the one active before.
            self.publish_point();
            let (commands, error) = self
                .script
                .eval_collecting_within(&format!("({mode})"), SYNC_HOOK_TIMEOUT);
            for command in commands {
                self.apply_command(command, cx);
            }
            if let Some(err) = error {
                self.echo(format!("auto-mode ({mode}): {err}"), cx);
            }
        }
        self.run_mode_hooks_once(cx);
        self.echo(format!("Visiting {name}"), cx);
        self.warn_if_locked(&path, cx);
        self.run_hook("find-file-hook"); // Emacs find-file-hook
        self.reconcile_watches(cx); // watch the newly-visited file (auto-revert)
    }

    /// A buffer name for visiting `path` that no open buffer uses. `base` (the
    /// file name) when free; otherwise Emacs uniquify's `post-forward-angle-
    /// brackets` style — `mod.rs<editor>`, adding parent directories until the
    /// suffix tells this file apart from every other open file of that name
    /// (`mod.rs<a/src>`), with a numeric `mod.rs<2>` as the last resort.
    ///
    /// Only the NEW buffer is named this way; existing buffers keep their
    /// names, since Scheme state (perspectives, buffer-locals, pane lists) is
    /// keyed by buffer name and a rename would orphan it.
    pub(super) fn unique_buffer_name(&self, base: &str, path: &Path) -> String {
        let taken = |n: &str| self.has_buffer(n);
        if !taken(base) {
            return base.to_string();
        }
        let identity = file_identity(path);
        // Other open files with the same file name, as canonical paths.
        let others: Vec<PathBuf> = self
            .docs()
            .filter_map(|d| d.path.as_deref())
            .map(file_identity)
            .filter(|p| *p != identity && p.file_name() == identity.file_name())
            .collect();
        uniquified_name(base, &identity, &others, taken)
    }
}

/// The naming rule behind [`Editor::unique_buffer_name`], pure for testing:
/// `base<dir>` with the fewest trailing parent directories of `path` that no
/// path in `others` shares, skipping names `taken` reports in use; numeric
/// `base<N>` when no directory suffix works.
fn uniquified_name(
    base: &str,
    path: &Path,
    others: &[PathBuf],
    taken: impl Fn(&str) -> bool,
) -> String {
    if !taken(base) {
        return base.to_string();
    }
    let dirs = |p: &Path| -> Vec<String> {
        p.parent()
            .map(|d| {
                d.components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let suffix = |parts: &[String], depth: usize| -> Option<String> {
        (depth <= parts.len()).then(|| parts[parts.len() - depth..].join("/"))
    };
    let mine = dirs(path);
    let theirs: Vec<Vec<String>> = others.iter().map(|p| dirs(p)).collect();
    for depth in 1..=mine.len() {
        let Some(s) = suffix(&mine, depth) else { break };
        let candidate = format!("{base}<{s}>");
        let distinct = theirs
            .iter()
            .all(|t| suffix(t, depth).as_deref() != Some(s.as_str()));
        if distinct && !taken(&candidate) {
            return candidate;
        }
    }
    (2..)
        .map(|n| format!("{base}<{n}>"))
        .find(|c| !taken(c))
        .expect("an unused numeric suffix exists")
}

#[cfg(test)]
mod tests {
    use super::{file_identity, uniquified_name};
    use std::path::PathBuf;

    #[test]
    fn duplicate_file_names_get_distinguishing_dir_suffixes() {
        let p = PathBuf::from;
        let taken = |names: &'static [&'static str]| move |n: &str| names.contains(&n);
        // Free name → as-is.
        assert_eq!(
            uniquified_name("mod.rs", &p("/x/src/script/mod.rs"), &[], taken(&[])),
            "mod.rs"
        );
        // The nearest differing parent dir.
        assert_eq!(
            uniquified_name(
                "mod.rs",
                &p("/x/src/script/mod.rs"),
                &[p("/x/src/editor/mod.rs")],
                taken(&["mod.rs"]),
            ),
            "mod.rs<script>"
        );
        // Same immediate parent → go up until they differ.
        assert_eq!(
            uniquified_name(
                "lib.rs",
                &p("/w/b/src/lib.rs"),
                &[p("/w/a/src/lib.rs")],
                taken(&["lib.rs"]),
            ),
            "lib.rs<b/src>"
        );
        // A non-file buffer holding the name (no path to compare) still gets
        // a dir suffix; an occupied suffixed name falls through to numbers.
        assert_eq!(
            uniquified_name("notes", &p("/n/notes"), &[], taken(&["notes"])),
            "notes<n>"
        );
        assert_eq!(
            uniquified_name("notes", &p("/notes"), &[], taken(&["notes"])),
            "notes<2>"
        );
    }

    #[test]
    fn file_identity_unifies_spellings_of_one_file() {
        let dir = std::env::temp_dir().join(format!("macros-identity-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("sub/f.txt");
        std::fs::write(&file, "x").unwrap();
        let dotted = dir.join("sub/../sub/./f.txt");
        assert_eq!(file_identity(&dotted), file_identity(&file));
        #[cfg(unix)]
        {
            let link = dir.join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(file_identity(&link), file_identity(&file));
        }
        // Not yet on disk: canonical dir + name, still matching other spellings.
        assert_eq!(
            file_identity(&dir.join("sub/../new.txt")),
            file_identity(&dir.join("new.txt"))
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// Editor-level regressions for buffer kill / redirect / pane bookkeeping, on
/// gpui's headless test platform (no Scheme runtime needed).
#[cfg(test)]
mod editor_state_tests {
    use gpui::{Entity, TestAppContext};

    use super::*;

    fn editor_with(cx: &mut TestAppContext, names: &[&str]) -> Entity<Editor> {
        crate::editor::test_context(cx);
        let editor = cx.new(Editor::new);
        editor.update(cx, |e, _| {
            for name in names {
                e.switch_to_doc(make_document(name.to_string(), None, "aéb\n"));
            }
        });
        editor
    }

    #[gpui::test]
    fn killing_a_modified_file_buffer_by_name_asks_first(cx: &mut TestAppContext) {
        // ibuffer `d`/`x` and helm's "Kill buffer" go through
        // `kill-buffer-named`: unsaved edits must get the same prompt as C-x k.
        let ed = editor_with(cx, &["notes.txt", "scratch", "main.rs"]);
        ed.update(cx, |e, cx| {
            let i = e.inactive_index("notes.txt").unwrap();
            e.inactive[i].path = Some(PathBuf::from("/tmp/notes.txt"));
            e.inactive[i].modified = true;
            e.kill_buffer_named_confirming("notes.txt", cx);
            assert!(e.doc("notes.txt").is_some(), "killed without asking");
            let purpose = e.minibuffer.as_ref().map(|m| m.purpose.clone());
            assert!(matches!(
                &purpose,
                Some(MinibufferPurpose::Confirm(PendingAction::KillBuffer(n))) if n == "notes.txt"
            ));
            // Declining keeps it; confirming kills it.
            e.mb_abort(cx);
            assert!(e.doc("notes.txt").is_some());
            e.perform(PendingAction::KillBuffer("notes.txt".into()), cx);
            assert!(e.doc("notes.txt").is_none());

            // The active buffer is guarded the same way.
            e.active.path = Some(PathBuf::from("/tmp/main.rs"));
            e.active.modified = true;
            e.kill_buffer_named_confirming("main.rs", cx);
            assert_eq!(e.active.name, "main.rs");
            assert!(e.minibuffer.is_some());
            e.mb_abort(cx);

            // A fileless buffer (or an unmodified file) just goes.
            let i = e.inactive_index("scratch").unwrap();
            e.inactive[i].modified = true;
            e.kill_buffer_named_confirming("scratch", cx);
            assert!(e.doc("scratch").is_none());
            assert!(e.minibuffer.is_none());
        });
    }

    fn inactive_names(e: &Editor) -> Vec<String> {
        e.inactive.iter().map(|d| d.name.clone()).collect()
    }

    #[gpui::test]
    fn render_redirect_follows_its_buffer_across_inactive_mutations(cx: &mut TestAppContext) {
        let ed = editor_with(cx, &["a", "b", "c", "d"]);
        ed.update(cx, |e, cx| {
            // Active "d"; redirect at "c".
            e.render_redirect = Some("c".into());
            // Removing an earlier inactive buffer shifts "c" down one slot.
            let first = e.inactive[0].name.clone();
            e.kill_buffer_named(&first, cx);
            let c = e.inactive_index("c");
            assert_eq!(e.redirect_index(), c, "{:?}", inactive_names(e));
            // Activating the redirected buffer ends the redirect (it's active).
            e.activate(c.unwrap(), false, cx);
            assert_eq!(e.active.name, "c");
            assert_eq!(e.render_redirect, None);
            // Killing the redirected buffer ends the redirect, so a later
            // buffer reusing the name doesn't inherit it.
            e.render_redirect = Some("b".into());
            e.kill_buffer_named("b", cx);
            assert_eq!(e.render_redirect, None);
            // Popping the last inactive buffer on an active kill.
            let last = e.inactive.last().unwrap().name.clone();
            e.render_redirect = Some(last);
            e.kill_active_buffer(cx);
            assert_eq!(e.render_redirect, None);
        });
    }

    #[gpui::test]
    fn killing_a_buffer_repoints_every_window_showing_it(cx: &mut TestAppContext) {
        let ed = editor_with(cx, &["a", "b"]);
        ed.update(cx, |e, cx| {
            // Two windows on "b".
            e.split_window(SplitAxis::Vertical, cx);
            assert_eq!(e.panes.len(), 2);
            assert!(e.panes.iter().all(|p| p.buffer == "b"));
            e.kill_active_buffer(cx);
            let shown = e.active.name.clone();
            assert_ne!(shown, "b");
            assert!(
                e.panes.iter().all(|p| p.buffer == shown),
                "every window left the killed buffer"
            );
            // An inactive buffer shown in the other window.
            let other = e.panes.iter().find(|p| p.id != e.selected_pane).unwrap().id;
            e.switch_to_doc(make_document("c".into(), None, "x"));
            let c_pane = e.panes.iter_mut().find(|p| p.id == other).unwrap();
            c_pane.buffer = "zzz".into();
            e.inactive.push(make_document("zzz".into(), None, "y"));
            e.kill_buffer_named("zzz", cx);
            let pane = e.panes.iter().find(|p| p.id == other).unwrap();
            assert_ne!(pane.buffer, "zzz");
            assert!(e.doc(&pane.buffer).is_some(), "repointed at a live buffer");
        });
    }

    #[gpui::test]
    fn retargeting_a_moved_path_repoints_the_buffers_visiting_it(cx: &mut TestAppContext) {
        let ed = editor_with(cx, &[]);
        ed.update(cx, |e, cx| {
            let visit = |e: &mut Editor, name: &str, path: &str| {
                e.switch_to_doc(make_document(name.into(), Some(path.into()), "x"));
            };
            visit(e, "one", "/r/x/one.txt");
            visit(e, "two", "/r/x/sub/two.txt");
            visit(e, "three", "/r/xy/three.txt");
            let path = |e: &Editor, name: &str| e.doc(name).and_then(|d| d.path.clone());
            // A moved directory carries the files under it (a sibling sharing the
            // name prefix does not move).
            e.retarget_file_buffers("/r/x/sub/", "/r/z", cx);
            assert_eq!(path(e, "two"), Some("/r/z/two.txt".into()));
            assert_eq!(path(e, "three"), Some("/r/xy/three.txt".into()));
            // A moved file (the active buffer is retargeted too), name kept.
            e.retarget_file_buffers("/r/xy/three.txt", "/r/3.txt", cx);
            assert_eq!(e.active.name, "three");
            assert_eq!(path(e, "three"), Some("/r/3.txt".into()));
            assert_eq!(path(e, "one"), Some("/r/x/one.txt".into()));
            // An empty path never matches everything.
            e.retarget_file_buffers("", "/elsewhere", cx);
            assert_eq!(path(e, "one"), Some("/r/x/one.txt".into()));
        });
    }

    #[gpui::test]
    fn selecting_a_pane_snaps_its_saved_point_to_a_char_boundary(cx: &mut TestAppContext) {
        let ed = editor_with(cx, &["a"]);
        ed.update(cx, |e, cx| {
            e.split_window(SplitAxis::Vertical, cx);
            let other = e.panes.iter().find(|p| p.id != e.selected_pane).unwrap().id;
            // Byte 2 is inside "é" (bytes 1..3 of "aéb").
            e.panes.iter_mut().find(|p| p.id == other).unwrap().point = 2;
            e.select_pane(other, cx);
            assert!(e.active.buffer.full_text().is_char_boundary(e.point()));
        });
    }

    #[gpui::test]
    fn displaced_grammar_prompt_is_asked_again(cx: &mut TestAppContext) {
        let ed = editor_with(cx, &["a"]);
        ed.update(cx, |e, cx| {
            e.pending_grammar_installs
                .push_back(highlights::grammar::InstallSpec {
                    id: "nim".into(),
                    repo: "https://example.invalid/tree-sitter-nim".into(),
                    rev: "main".into(),
                    extensions: vec!["nim".into()],
                    subdir: None,
                    symbol: None,
                    highlights_path: None,
                });
            e.resume_grammar_prompt(cx);
            let purpose = |e: &Editor| e.minibuffer.as_ref().map(|m| m.purpose.clone());
            assert!(matches!(
                purpose(e),
                Some(MinibufferPurpose::ConfirmGrammarInstall)
            ));
            // Another read replaces the prompt; closing it re-asks.
            e.open_minibuffer("Find file: ", MinibufferPurpose::FindFile, "", cx);
            e.mb_abort(cx);
            assert!(matches!(
                purpose(e),
                Some(MinibufferPurpose::ConfirmGrammarInstall)
            ));
            assert_eq!(e.pending_grammar_installs.len(), 1);
            // Declining advances the queue and leaves the minibuffer free.
            e.mb_abort(cx);
            assert!(e.pending_grammar_installs.is_empty());
            assert!(e.minibuffer.is_none());
        });
    }
}
