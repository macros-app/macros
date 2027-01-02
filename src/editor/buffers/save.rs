//! Buffer saving, writing, auto-revert, fs-watching, and quit prompts.

use std::path::{Path, PathBuf};

use gpui::{Context, ExternalPaths, Window};
use notify_debouncer_mini::notify::RecursiveMode;

use crate::buffer::Buffer;

use super::super::*;
use super::*;

/// Apply declarative save-time text hygiene (`delete-trailing-whitespace-on-save`
/// and `require-final-newline`). Preserves CRLF line endings where present and
/// returns `None` when the text is already clean.
pub(in crate::editor) fn apply_save_hygiene_text(
    text: &str,
    trim_trailing: bool,
    require_final_newline: bool,
) -> Option<String> {
    if !trim_trailing && !require_final_newline {
        return None;
    }
    let mut out = if trim_trailing {
        let mut buf = String::with_capacity(text.len() + 1);
        for segment in text.split_inclusive('\n') {
            if let Some(body) = segment.strip_suffix("\r\n") {
                buf.push_str(body.trim_end_matches([' ', '\t']));
                buf.push_str("\r\n");
            } else if let Some(body) = segment.strip_suffix('\n') {
                buf.push_str(body.trim_end_matches([' ', '\t']));
                buf.push('\n');
            } else {
                buf.push_str(segment.trim_end_matches([' ', '\t']));
            }
        }
        buf
    } else {
        text.to_string()
    };
    if require_final_newline && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    (out != text).then_some(out)
}

impl Editor {
    /// Apply `delete-trailing-whitespace-on-save` and `require-final-newline`
    /// to the active text buffer (no-op for hex/grid/special buffers).
    pub(in crate::editor) fn apply_active_save_hygiene(&mut self, cx: &mut Context<Self>) {
        if self.active.hex.is_some() || self.active.grid.is_some() || self.active.special.is_some()
        {
            return;
        }
        let Some(settings) = cx.try_global::<crate::settings::Settings>() else {
            return;
        };
        let lang = self.active_language();
        let mode = lang.as_deref().unwrap_or_else(|| self.active.modes.major());
        let trim = settings.delete_trailing_whitespace_on_save_for(Some(mode));
        let nl = settings.require_final_newline_for(Some(mode));
        if !trim && !nl {
            return;
        }
        let current = self.active.buffer.full_text();
        if let Some(cleaned) = apply_save_hygiene_text(&current, trim, nl) {
            let name = self.active.name.clone();
            self.set_buffer_text(&name, &cleaned, cx);
        }
    }

    /// Apply `delete-trailing-whitespace-on-save` and `require-final-newline`
    /// to an inactive text buffer before writing it to disk.
    pub(in crate::editor) fn apply_inactive_save_hygiene(
        &mut self,
        idx: usize,
        cx: &Context<Self>,
    ) {
        let Some(doc) = self.inactive.get(idx) else {
            return;
        };
        if doc.hex.is_some() || doc.grid.is_some() || doc.special.is_some() {
            return;
        }
        let Some(settings) = cx.try_global::<crate::settings::Settings>() else {
            return;
        };
        let mode = doc
            .modes
            .active_language()
            .unwrap_or_else(|| doc.modes.major());
        let trim = settings.delete_trailing_whitespace_on_save_for(Some(mode));
        let nl = settings.require_final_newline_for(Some(mode));
        if !trim && !nl {
            return;
        }
        let current = doc.buffer.full_text();
        if let Some(cleaned) = apply_save_hygiene_text(&current, trim, nl) {
            self.replace_inactive_text(idx, &cleaned, true);
        }
    }
    /// Open files dropped onto the window from the OS (Finder, a terminal, etc.).
    ///
    /// When dropped onto a running terminal pane, files are sent to the
    /// terminal instead of replacing it with an editor buffer: local terminals
    /// receive the shell-escaped local path(s), and multiplexed remote
    /// terminals upload regular files to the host and paste the staged
    /// host-side path(s).
    ///
    /// When dropped onto a writable Writer (`prose-mode`) pane, supported
    /// raster images are inserted as standalone Markdown image blocks
    /// (`![](relative/path)`) rather than opening their raw bytes in hex-mode.
    ///
    /// Otherwise each dropped file is visited in its own buffer, in the pane it
    /// was dropped on, as `find_file` would open it: CSV/TSV/xlsx as a grid,
    /// binary files as hex, the rest as text. A dropped folder opens in dired
    /// (the last one, when several are dropped). Files load in the background,
    /// so whichever finishes last is shown.
    pub(in crate::editor) fn on_drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drop_pos = window.mouse_position();
        if let Some(pane) = self.pane_at_position(drop_pos)
            && pane != self.selected_pane
        {
            self.select_pane(pane, cx);
        }
        if let Some(tid) = self.active_running_terminal_id()
            && self.terminal_drop_files(tid, paths.paths(), cx)
        {
            return;
        }
        let (dirs, files): (Vec<_>, Vec<_>) = paths.paths().iter().partition(|p| p.is_dir());
        if self.is_prose() && !self.active.read_only {
            let (images, other_files): (Vec<_>, Vec<_>) = files
                .into_iter()
                .partition(|p| crate::prose::image::is_supported_image_path(p));
            if !images.is_empty() {
                self.prose_drop_images(&images, Some(drop_pos), cx);
                if other_files.is_empty() && dirs.is_empty() {
                    return;
                }
            }
            for path in other_files {
                self.find_file(&path.to_string_lossy(), cx);
            }
        } else {
            for path in files {
                self.find_file(&path.to_string_lossy(), cx);
            }
        }
        // dired shows one directory: the last one dropped.
        if let Some(dir) = dirs.last() {
            let dir = format!("{}/", dir.to_string_lossy().trim_end_matches('/'));
            self.publish_point();
            self.script.dispatch_action("dired-in", Some(&dir));
            if dirs.len() > 1 {
                self.echo(
                    format!("Showing {dir} — dired shows one folder at a time"),
                    cx,
                );
            }
        }
    }

    /// `:w <file>` — write the buffer's text to a given path (Vim save-as). The
    /// buffer keeps its own file; this just drops a copy.
    pub(in crate::editor) fn write_buffer_to(&mut self, path: &str, cx: &mut Context<Self>) {
        let target = expand_path(path.trim());
        self.grid_commit_pending(cx);
        let same = |p: &Path| file_identity(p) == file_identity(Path::new(&target));
        let own_file = self.active.path.as_deref().is_some_and(same);
        // A sheet of a workbook with several sheets writes them all: over the
        // workbook's own file that's a save of it, elsewhere a copy.
        if let Some(book) = self.active_book()
            && book.borrow().names.len() > 1
        {
            let lossy = self
                .active
                .grid
                .as_deref()
                .is_some_and(|g| !g.xlsx.lossy.is_empty());
            let over_book = book.borrow().path.as_deref().is_some_and(same);
            if over_book && !lossy {
                self.grid_save_book(&book, cx);
                return;
            }
            self.grid_flush_book(&book);
        }
        // A grid written as `.tsv` (from a `.csv`, or the reverse) switches
        // delimiter to match the new extension.
        let bytes = match self.active.grid.as_deref() {
            // Only part of the file is parsed yet: writing now would save
            // just that part.
            Some(g) if g.loading.is_some() => Err(std::io::Error::other(
                "still loading — write it once the load finishes",
            )),
            // One sheet of a workbook written over the workbook would drop
            // its other sheets.
            Some(g) if g.xlsx.source.as_deref().is_some_and(same) => Err(std::io::Error::other(
                "this is one sheet of that workbook — writing it there would drop the others; \
                 save it under another name",
            )),
            // A protected .xlsx is never written over itself (save_bytes says
            // why).
            Some(g) if own_file && !g.xlsx.lossy.is_empty() => self.active.save_bytes(),
            Some(g) => g.bytes_for(Path::new(&target)),
            None => self.active.save_bytes(),
        };
        match bytes.and_then(|b| crate::save::write_now(Path::new(&target), &b)) {
            Ok(()) => {
                // Writing a grid to its own file is a save.
                if own_file && let Some(g) = self.active.grid.as_deref_mut() {
                    g.saved_externally();
                    self.active.modified = false;
                }
                if own_file && let Some(h) = self.active.hex.as_deref_mut() {
                    h.saved();
                    self.active.modified = false;
                }
                self.echo(format!("Wrote {target}"), cx)
            }
            Err(err) => self.echo(format!("Save failed: {err}"), cx),
        }
    }

    /// Open `path` in a window *other* than the selected one — the sidebar
    /// pattern (dired-sidebar/dired): `RET` on a file keeps the tree and shows the
    /// file as a primary buffer in the current tab group's previously focused
    /// editing pane (focusing an existing non-sidebar pane if already visible
    /// here, falling back to the first other non-sidebar pane, or splitting if
    /// the selected pane is the only one). Never shifts to another tab group.
    pub(in crate::editor) fn open_file_other_window(
        &mut self,
        path: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let expanded = PathBuf::from(expand_path(trimmed));
        if expanded.as_os_str().is_empty() {
            return;
        }
        let canonical = crate::remote::canonical(&expanded).unwrap_or(expanded);
        if crate::remote::parse_path(&canonical).is_none()
            && self.active_workspace_host().is_remote()
        {
            self.ensure_local_workspace(cx);
        }

        // If another non-sidebar pane in the current tab group already displays
        // this file, focus it instead of duplicating it into a second pane.
        let identity = file_identity(&canonical);
        if let Some(pane_id) = self.pane_visiting_in_current_tab_group(&identity, true) {
            self.select_pane(pane_id, cx);
            self.clear_pane_ephemeral(pane_id);
            self.clear_non_primary_if_active_primary();
            self.echo(format!("Switched to {}", self.active.name), cx);
            cx.notify();
            return;
        }

        let leaves = self.layout.leaves();
        let is_sidebar_pane = |id: usize| -> bool {
            self.pane(id)
                .and_then(|p| self.doc(&p.buffer))
                .is_some_and(panes::is_dired_file_tree_doc)
        };
        let other = self
            .last_pane
            .filter(|&id| id != self.selected_pane && leaves.contains(&id) && !is_sidebar_pane(id))
            .or_else(|| {
                leaves
                    .iter()
                    .copied()
                    .find(|&id| id != self.selected_pane && !is_sidebar_pane(id))
            })
            .or_else(|| leaves.iter().copied().find(|&id| id != self.selected_pane));
        let target = match other {
            Some(id) => id,
            None => {
                // Narrow split: the sidebar (the current pane) keeps this share.
                const SIDEBAR_SPLIT_RATIO: f32 = 0.22;
                let new_id = self.next_pane_id; // split assigns this id to the new pane
                self.split_window_ratio(SplitAxis::Horizontal, SIDEBAR_SPLIT_RATIO, cx);
                self.mark_pane_ephemeral(new_id);
                new_id
            }
        };
        self.select_pane(target, cx);
        let async_target = self
            .active_workspace_host()
            .is_local()
            .then(|| self.active_tab_group_id().map(|id| (id, target)))
            .flatten();
        self.find_file_in_target_pane(trimmed, async_target, cx);
    }

    /// `:e!` / `M-x revert-buffer`: re-read the visited file from disk,
    /// discarding unsaved changes. Point is kept (clamped to the new length).
    pub(in crate::editor) fn revert_buffer(&mut self, cx: &mut Context<Self>) {
        if self.active.grid.is_some() {
            self.grid_revert(cx);
            return;
        }
        if self.active.hex.is_some() {
            self.hex_revert(cx);
            return;
        }
        let Some(path) = self.active.path.clone() else {
            self.echo("Buffer is not visiting a file", cx);
            return;
        };
        if let Some(remote) = crate::remote::parse_path(&path) {
            return self.remote_revert(path, remote, cx);
        }
        let stamp = crate::save::stamp(&path);
        match std::fs::read_to_string(&path) {
            Ok(contents) => {
                let point = self.point();
                self.replace_whole_buffer_force(&contents, point, cx);
                self.active.modified = false;
                crate::save::note_synced(&path, stamp, contents.as_bytes());
                self.echo(format!("Reverted {}", self.active.name), cx);
            }
            Err(err) => self.echo(format!("Revert failed: {err}"), cx),
        }
    }

    /// Foreground handler for a debounced batch of changed paths. For each path:
    /// auto-revert the buffer visiting it (when `auto-revert` is on), and, if it
    /// lives under a watched directory, schedule that dir's `directory-changed-hook`
    /// (deduped so a 50-file change refreshes dired-sidebar/dired once, not 50 times).
    pub(in crate::editor) fn on_fs_events(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        // An empty batch is a rescan request (the OS watcher missed events):
        // re-check everything we watch.
        let paths = if paths.is_empty() {
            let mut all: Vec<PathBuf> = self.fs.watched.iter().cloned().collect();
            all.extend(self.fs.trees.iter().cloned());
            all
        } else {
            paths
        };
        let auto_revert = cx.global::<crate::settings::Settings>().auto_revert();
        let mut changed_dirs: Vec<PathBuf> = Vec::new();
        for path in &paths {
            if auto_revert {
                self.auto_revert_file(path, cx);
            }
            // A non-recursive dir watch reports its immediate children, so the
            // watched dir is the changed path's parent — or the path itself if a
            // watched dir's own entry (rename/attrs) is what fired.
            for dir in [path.parent(), Some(path.as_path())].into_iter().flatten() {
                if self.fs.dirs.contains(dir) && !changed_dirs.iter().any(|d| d == dir) {
                    changed_dirs.push(dir.to_path_buf());
                }
            }
            // Recursive roots: a change anywhere in the subtree fires the hook
            // with the ROOT, deduped so a bulk change refreshes magit once.
            for root in &self.fs.trees {
                if path.starts_with(root) && !changed_dirs.iter().any(|d| d == root) {
                    changed_dirs.push(root.clone());
                }
            }
        }
        for dir in changed_dirs {
            self.dispatch_dir_changed(&dir);
        }
    }

    /// React to an external change to `path`: if a file-visiting buffer holds it
    /// and has no unsaved edits, re-read it from disk. Buffers with unsaved changes
    /// are left intact (a one-line warning is echoed) so we never lose the user's
    /// work. Our own saves are absorbed for free: the on-disk text then equals the
    /// buffer's, so the content check below short-circuits with no revert.
    pub(in crate::editor) fn auto_revert_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        // Only touch disk if some buffer actually visits this path — a watched
        // directory reports churn in files we don't have open, and reading those
        // would be pure waste.
        let visited = self.docs().any(|d| d.path.as_deref() == Some(path));
        if !visited {
            return;
        }
        if self.grid_auto_revert(path, cx) || self.hex_auto_revert(path, cx) {
            return;
        }
        let stamp = crate::save::stamp(path);
        let Ok(disk) = std::fs::read_to_string(path) else {
            return; // unreadable / mid-rename / deleted — leave the buffer as-is
        };
        // The buffer now matches the file (or has just been made to).
        let synced = || crate::save::note_synced(path, stamp, disk.as_bytes());
        if self.active.path.as_deref() == Some(path) {
            if self.active.buffer.full_text() == disk {
                synced();
                return; // identical (e.g. our own write) — nothing to revert
            }
            if self.active.modified {
                self.echo(
                    format!("{} changed on disk (unsaved edits kept)", self.active.name),
                    cx,
                );
                return;
            }
            let point = self.point();
            self.replace_whole_buffer_force(&disk, point, cx);
            self.active.modified = false;
            synced();
            self.echo(
                format!("Reverted {} (changed on disk)", self.active.name),
                cx,
            );
            return;
        }
        if let Some(idx) = self
            .inactive
            .iter()
            .position(|d| d.path.as_deref() == Some(path))
        {
            let doc = &self.inactive[idx];
            if doc.buffer.full_text() == disk {
                synced();
                return;
            }
            let name = doc.name.clone();
            if doc.modified {
                self.echo(format!("{name} changed on disk (unsaved edits kept)"), cx);
                return;
            }
            // Replace the text in place: rebuilding the document would drop its
            // buffer-locals, breakpoint dots, overlays and window positions.
            self.replace_inactive_text(idx, &disk, false);
            self.inactive[idx].modified = false;
            synced();
            self.echo(format!("Reverted {name} (changed on disk)"), cx);
        }
    }

    /// Replace inactive document `idx`'s whole text in place, keeping its
    /// buffer-local state (locals, overlays, gutter dots, mode). `undoable`
    /// records the change as one undo step (an LSP edit); otherwise history
    /// restarts (a revert from disk, which old records no longer match). Its
    /// selection and every window showing it are clamped to the new text, and
    /// its language servers get the new text, and its highlighting is reparsed.
    pub(in crate::editor) fn replace_inactive_text(
        &mut self,
        idx: usize,
        new: &str,
        undoable: bool,
    ) {
        let doc = &mut self.inactive[idx];
        let old = doc.buffer.full_text();
        if undoable {
            doc.undo.record(UndoRecord {
                at: 0,
                removed: old.clone(),
                inserted: new.to_string(),
            });
            doc.modified = true;
        } else {
            doc.undo = UndoTree::default();
        }
        doc.buffer.replace(0..old.len(), new);
        // A window still showing this buffer paints from its tree: reparse
        // now, or that pane reads stale node ranges against the new text.
        if let Some(h) = doc.highlighter.as_mut() {
            h.set_text(doc.buffer.rope());
        }
        let snap = |p: usize| doc.buffer.snap(p);
        doc.selected_range = snap(doc.selected_range.start)..snap(doc.selected_range.end);
        if let Some(n) = doc.narrow.take() {
            let s = snap(n.start);
            let e = snap(n.end).max(s);
            if e > s && (s > 0 || e < doc.buffer.len()) {
                doc.narrow = Some(s..e);
                let cs = doc.selected_range.start.clamp(s, e);
                let ce = doc.selected_range.end.clamp(s, e).max(cs);
                doc.selected_range = cs..ce;
            }
        }
        let (doc_id, name, uri) = (doc.id, doc.name.clone(), document_uri(doc));
        let narrow = doc.narrow.clone();
        for pane in self.panes.iter_mut().filter(|p| p.buffer == name) {
            let mut p = self.inactive[idx].buffer.snap(pane.point);
            if let Some(n) = &narrow {
                p = p.clamp(n.start, n.end);
            }
            pane.point = p;
        }
        self.lsp_sync_document(&uri, new);
        self.multiplexer_host_on_doc_replaced(doc_id);
    }

    /// Fire every `directory-changed-hook` function with `dir` as its argument, so
    /// a Scheme view (dired-sidebar/dired) can re-render if `dir` is the one it shows.
    /// No-op — and no thread hop — when nothing is registered on the hook.
    pub(in crate::editor) fn dispatch_dir_changed(&mut self, dir: &Path) {
        self.run_hook_arg("directory-changed-hook", &dir.to_string_lossy());
    }

    /// Call every function registered on `hook` with the single string `arg`
    /// (`directory-changed-hook`'s dir, `terminal-exit-hook`'s buffer name).
    /// No-op — and no thread hop — when nothing is registered on the hook.
    pub(in crate::editor) fn run_hook_arg(&mut self, hook: &str, arg: &str) {
        let Some(functions) = self.hooks.get(hook).filter(|f| !f.is_empty()).cloned() else {
            return;
        };
        self.publish_point();
        for function in functions {
            self.script.dispatch_action(&function, Some(arg));
        }
    }

    /// Sync the OS watcher with what should be watched right now: every Scheme-
    /// requested directory, plus — when `auto-revert` is on — every file-visiting
    /// buffer. Diffs against `fs_watched` so only the delta is (un)watched. Cheap
    /// and idempotent; call it whenever the buffer set or the option changes.
    pub(in crate::editor) fn reconcile_watches(&mut self, cx: &mut Context<Self>) {
        if self.fs.debouncer.is_none() {
            return;
        }
        let mut desired: HashSet<PathBuf> = self.fs.dirs.clone();
        if cx.global::<crate::settings::Settings>().auto_revert() {
            desired.extend(self.docs().filter_map(|d| d.path.clone()));
        }
        // Remote files and directories can't be watched (auto-revert and
        // dired's live refresh are local-only): `g` / `revert-buffer` re-read.
        desired.retain(|p| !crate::remote::is_remote(p));
        let debouncer = self.fs.debouncer.as_mut().unwrap();
        for path in &desired {
            if !self.fs.watched.contains(path)
                && debouncer
                    .watcher()
                    .watch(path, RecursiveMode::NonRecursive)
                    .is_ok()
            {
                self.fs.watched.insert(path.clone());
            }
        }
        let stale: Vec<PathBuf> = self.fs.watched.difference(&desired).cloned().collect();
        for path in stale {
            let _ = debouncer.watcher().unwatch(&path);
            self.fs.watched.remove(&path);
        }

        // Recursive roots (magit repo watch) — same delta dance, recursive mode.
        let want_rec = self.fs.trees.clone();
        for path in &want_rec {
            if !self.fs.watched_recursive.contains(path)
                && debouncer
                    .watcher()
                    .watch(path, RecursiveMode::Recursive)
                    .is_ok()
            {
                self.fs.watched_recursive.insert(path.clone());
            }
        }
        let stale_rec: Vec<PathBuf> = self
            .fs
            .watched_recursive
            .difference(&want_rec)
            .cloned()
            .collect();
        for path in stale_rec {
            let _ = debouncer.watcher().unwatch(&path);
            self.fs.watched_recursive.remove(&path);
        }
    }

    /// `C-x b`: switch to an already-open buffer by name. If the buffer is
    /// displayed in a different workspace tab group (and not in the currently
    /// focused group), shifts to that tab group and focuses its pane instead of
    /// pulling the buffer into the current pane.
    pub(in crate::editor) fn switch_to_buffer(&mut self, name: &str, cx: &mut Context<Self>) {
        self.switch_to_buffer_ex(name, true, cx);
    }

    /// [`switch_to_buffer`](Self::switch_to_buffer) with explicit intent:
    /// `deliberate` is false when a pane-focus change (`select_pane`) surfaces a
    /// buffer, so the perspectives title bar doesn't follow that incidental
    /// activation into another project (and never shifts tab groups).
    pub(in crate::editor) fn switch_to_buffer_ex(
        &mut self,
        name: &str,
        deliberate: bool,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim();
        if name == self.active.name {
            cx.notify();
            return;
        }
        if deliberate && !self.suppress_tab_group_shift {
            if self.switch_to_other_tab_group_for_buffer(name, true, cx) {
                return;
            }
            // Enforce host-workspace isolation: never display a remote buffer
            // inside a local workspace tab (or another host's workspace tab),
            // and never display a local buffer inside a remote workspace tab.
            if let Some(target_doc) = self.doc_by_name(name) {
                if let Some(remote) = target_doc.remote.as_deref() {
                    let alias = remote.host_alias.clone();
                    let remote_name = remote.remote_name.clone();
                    if self.multiplexer_open_remote_buffer_in_structured_group(
                        &alias,
                        &remote_name,
                        cx,
                    ) {
                        return;
                    }
                    let needs_remote_ws = match self.active_workspace_host() {
                        WorkspaceHost::Local => true,
                        WorkspaceHost::RemoteHost(a) => a != &alias,
                        WorkspaceHost::RemoteTabGroup { alias: a, .. } => {
                            a != &alias || !self.panes.iter().any(|p| p.buffer == name)
                        }
                    };
                    if needs_remote_ws {
                        self.switch_to_remote_host_workspace(&alias, name, cx);
                        return;
                    }
                } else if self.active_workspace_host().is_remote() {
                    self.ensure_local_workspace(cx);
                    if let Some(pane_id) = self.pane_showing_buffer(name) {
                        if pane_id != self.selected_pane {
                            self.select_pane(pane_id, cx);
                        }
                        cx.notify();
                        return;
                    }
                    if self.active.name == name {
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.switch_to_buffer_in_current_pane(name, deliberate, cx);
    }

    /// Switch the currently selected pane to `name` without shifting workspace
    /// tab groups (for explicit in-place operations like `new_workspace_tab`,
    /// `switch_to_buffer_other_window`, and "Open in Split").
    pub(in crate::editor) fn switch_to_buffer_in_current_pane(
        &mut self,
        name: &str,
        deliberate: bool,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim();
        if name == self.active.name {
            cx.notify();
            return;
        }
        match self.inactive_index(name) {
            Some(index) => {
                self.activate(index, deliberate, cx);
                if deliberate
                    && self.local_workspace_tab_count() >= 2
                    && self.active_workspace_host().is_local()
                {
                    let tier = super::super::titlebar_menu::doc_tab_tier(&self.active);
                    self.workspace_tabs[self.active_workspace_idx].show_non_primary = !matches!(
                        tier,
                        super::super::titlebar_menu::BufferTabTier::Primary
                            | super::super::titlebar_menu::BufferTabTier::Placeholder
                    );
                }
            }
            None => self.echo(format!("No buffer named {name}"), cx),
        }
    }

    /// `C-x C-s`: write the active buffer back to its file.
    pub(in crate::editor) fn save_buffer(&mut self, cx: &mut Context<Self>) {
        self.save_buffer_ex(true, cx);
    }

    /// [`save_buffer`](Self::save_buffer); with `check_disk`, first ask before
    /// overwriting a file something else changed since the buffer read it.
    pub(in crate::editor) fn save_buffer_ex(&mut self, check_disk: bool, cx: &mut Context<Self>) {
        if let Some(remote) = self.active.remote.clone() {
            if let Some(conn) = self
                .multiplexer_clients
                .connections
                .get(&remote.host_alias)
                .filter(|c| c.connected && !remote.disconnected)
            {
                conn.handle
                    .send(crate::multiplexer::protocol::ClientMsg::SaveBuffer {
                        buf_id: remote.remote_buf_id,
                    });
                self.echo(format!("multiplexer: saving {}…", self.active.name), cx);
            } else {
                self.echo(
                    format!("multiplexer: not connected to '{}'", remote.host_alias),
                    cx,
                );
            }
            return;
        }
        if !check_disk && let Some(path) = self.active_save_target() {
            crate::save::allow_overwrite(&path);
        }
        if check_disk
            && let Some(path) = self.active_save_target()
            && crate::save::changed_on_disk(&path)
        {
            let file = path.file_name().map_or_else(
                || path.display().to_string(),
                |f| f.to_string_lossy().into_owned(),
            );
            self.open_confirm(
                &format!("{file} changed on disk since it was read; save over it anyway?"),
                PendingAction::SaveOverChanged(self.active.name.clone()),
                cx,
            );
            return;
        }
        if self.active.grid.is_some() {
            self.grid_save(cx);
            return;
        }
        if self.active.path.is_none() {
            self.echo("Buffer is not visiting a file", cx);
            return;
        }
        if self.active.hex.is_some() {
            // Bytes: no formatter runs over them.
            self.run_hook_blocking("before-save-hook", cx);
            self.write_active_to_disk(cx);
            return;
        }
        if self.formatting_for_save.contains_key(&self.active_uri()) {
            // The format's response (or its timeout) writes this buffer.
            self.echo("Save pending (waiting on formatting)", cx);
            return;
        }
        // Run synchronous before-save hooks (e.g. a shell formatter), then — if
        // this language formats via LSP on save — kick off the (async) format
        // and defer the write to its response.
        self.run_hook_blocking("before-save-hook", cx);
        if self.start_lsp_format_on_save(cx) {
            return;
        }
        self.write_active_to_disk(cx);
    }

    /// `(edit-file-text path callback)`: hand `callback` the text of `path` —
    /// its visiting buffer's when one is open, else the file's — remembering
    /// what that text was based on, so [`set_file_text`](Self::set_file_text)
    /// can tell whether it changed in between. `attempt` counts re-runs.
    pub(in crate::editor) fn edit_file_text(
        &mut self,
        path: String,
        callback: String,
        attempt: u8,
        cx: &mut Context<Self>,
    ) {
        let file = PathBuf::from(crate::util::expand_tilde(&path));
        let identity = file_identity(&file);
        let visiting = self
            .docs()
            .find(|d| visits_identity(d, &identity))
            .map(|d| {
                (
                    d.name.clone(),
                    d.grid.is_some(),
                    d.hex.is_some(),
                    d.buffer.tick(),
                )
            });
        let (text, base) = if let Some((name, grid, hex, tick)) = visiting {
            if grid {
                self.echo(format!("Not changed: {name} is open as a grid"), cx);
                return;
            }
            if hex {
                self.echo(format!("Not changed: {name} is open as hex"), cx);
                return;
            }
            let text = self
                .buffer_named(&name)
                .map(Buffer::full_text)
                .unwrap_or_default();
            (text, FileEditBase::Buffer { name, tick })
        } else {
            let stamp = crate::save::stamp(&file);
            match std::fs::read_to_string(&file) {
                Ok(text) => (text, FileEditBase::File(stamp)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    (String::new(), FileEditBase::File(None))
                }
                Err(err) => {
                    self.echo(format!("Not changed: {}: {err}", file.display()), cx);
                    return;
                }
            }
        };
        self.file_edits.insert(
            identity,
            FileEdit {
                callback: callback.clone(),
                base,
                attempt,
            },
        );
        self.publish_point();
        let call = format!(
            "({callback} {} {})",
            crate::script::steel_quote(&path),
            crate::script::steel_quote(&text)
        );
        self.script.dispatch(&call, false);
    }

    /// `(set-file-text path text)`, the answer to [`edit_file_text`]: write
    /// `text` into the visiting buffer (one undoable edit, left unsaved) or,
    /// when no buffer has the file, atomically into the file. If what the
    /// callback was given has changed since, it is run again on the new text.
    ///
    /// [`edit_file_text`]: Self::edit_file_text
    pub(in crate::editor) fn set_file_text(
        &mut self,
        path: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        /// Re-runs before giving up on text that keeps changing underneath.
        const MAX_ATTEMPTS: u8 = 3;
        let file = PathBuf::from(crate::util::expand_tilde(&path));
        let identity = file_identity(&file);
        let Some(edit) = self.file_edits.remove(&identity) else {
            self.echo(
                format!("set-file-text: {path} wasn't read with edit-file-text"),
                cx,
            );
            return;
        };
        let visiting = self
            .docs()
            .find(|d| visits_identity(d, &identity))
            .map(|d| (d.name.clone(), d.buffer.tick()));
        let unchanged = match (&edit.base, &visiting) {
            (FileEditBase::Buffer { name, tick }, Some((now_name, now_tick))) => {
                name == now_name && tick == now_tick
            }
            (FileEditBase::File(stamp), None) => crate::save::stamp(&file) == *stamp,
            // Opened or killed in between: the text came from the other one.
            _ => false,
        };
        if !unchanged {
            if edit.attempt + 1 >= MAX_ATTEMPTS {
                self.echo(format!("Not changed: {path} kept changing; try again"), cx);
            } else {
                self.edit_file_text(path, edit.callback, edit.attempt + 1, cx);
            }
            return;
        }
        match visiting {
            Some((name, _)) => self.set_buffer_text(&name, &text, cx),
            None => {
                if let Some(dir) = file.parent()
                    && !dir.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Err(err) = crate::save::atomic_write(&file, text.as_bytes()) {
                    self.echo(format!("Not changed: {}: {err}", file.display()), cx);
                }
            }
        }
    }

    /// Make buffer `name`'s text `new` as one undoable edit that marks it
    /// modified. The active buffer gets only the span that differs, so point,
    /// marks and overlays outside it stay where they were.
    fn set_buffer_text(&mut self, name: &str, new: &str, cx: &mut Context<Self>) {
        if self.active.name == name {
            let old = self.active.buffer.full_text();
            let (start, old_end, new_end) = differing_span(&old, new);
            if start == old_end && start == new_end {
                return;
            }
            let point = self.point();
            let tick = self.active.buffer.tick();
            self.edit(start..old_end, &new[start..new_end]);
            if self.active.buffer.tick() != tick {
                let next_point = if point >= old_end {
                    point - old_end + new_end
                } else if point > start {
                    start + (new_end - start).min(point - start)
                } else {
                    point
                };
                let clamped = self.clamp_accessible(self.active.buffer.snap(next_point));
                self.collapse_to(clamped);
            }
            cx.notify();
        } else if let Some(idx) = self.inactive_index(name) {
            self.replace_inactive_text(idx, new, true);
            cx.notify();
        }
    }

    /// The file saving the active buffer writes: its workbook's, for a sheet of
    /// a workbook that saves whole; otherwise its own.
    pub(in crate::editor) fn active_save_target(&self) -> Option<PathBuf> {
        if let Some(book) = self.active_book()
            && book.borrow().saves_whole(self.active.path.is_some())
        {
            return book.borrow().path.clone();
        }
        self.active.path.clone()
    }

    /// Save every modified file-visiting buffer (Emacs `save-some-buffers`).
    /// Inactive buffers are written synchronously here; the active one goes
    /// through the normal (async, hook-running) save path.
    pub(in crate::editor) fn save_some_buffers(&mut self, cx: &mut Context<Self>) {
        let mut saved = 0;
        // Failed inactive writes are reported (and keep `modified` set) rather
        // than being silently dropped from the count.
        let mut failed: Vec<String> = Vec::new();
        let mut saved_uris = Vec::new();
        let mut saved_multiplexer_ids = Vec::new();
        let mut written: Vec<PathBuf> = Vec::new();
        let mut multiplexer_remote_saves: Vec<(String, u64)> = Vec::new();
        // Remote buffers save asynchronously (network I/O stays off the UI
        // thread), each reporting its own failure.
        let mut remote = Vec::new();
        // Workbooks with several sheets save whole, once each.
        failed.extend(self.grid_save_modified_books(true));
        for idx in 0..self.inactive.len() {
            let is_modified = self.inactive[idx].modified;
            if is_modified && let Some(r) = self.inactive[idx].remote.as_deref() {
                if !r.disconnected {
                    multiplexer_remote_saves.push((r.host_alias.clone(), r.remote_buf_id));
                }
                continue;
            }
            if is_modified && let Some(path) = self.inactive[idx].path.clone() {
                if crate::remote::is_remote(&path) && self.inactive[idx].grid.is_none() {
                    self.apply_inactive_save_hygiene(idx, cx);
                    let doc = &mut self.inactive[idx];
                    doc.modified = false;
                    saved += 1;
                    // A hex buffer's bytes, else the text.
                    let text = match doc.hex.as_deref_mut() {
                        Some(h) => {
                            h.saved();
                            h.data.bytes().to_vec()
                        }
                        None => doc.buffer.full_text().into_bytes(),
                    };
                    remote.push((doc.name.clone(), path, text, document_uri(doc)));
                    continue;
                }
                if crate::save::changed_on_disk(&path) {
                    failed.push(changed_on_disk_failure(&self.inactive[idx].name));
                    continue;
                }
                self.apply_inactive_save_hygiene(idx, cx);
                let doc = &mut self.inactive[idx];
                match doc
                    .save_bytes()
                    .and_then(|b| crate::save::write_now(&path, &b))
                {
                    Ok(()) => {
                        doc.mark_saved();
                        saved += 1;
                        saved_uris.push(document_uri(doc));
                        saved_multiplexer_ids.push(doc.id);
                        written.push(path);
                    }
                    Err(err) => failed.push(format!("{}: {err}", doc.name)),
                }
            }
        }
        for (alias, buf_id) in multiplexer_remote_saves {
            if let Some(conn) = self
                .multiplexer_clients
                .connections
                .get(&alias)
                .filter(|c| c.connected)
            {
                conn.handle
                    .send(crate::multiplexer::protocol::ClientMsg::SaveBuffer { buf_id });
                saved += 1;
            }
        }
        for id in saved_multiplexer_ids {
            self.multiplexer_host_on_buffer_updated(id);
        }
        for uri in saved_uris {
            self.lsp_did_save(&uri);
        }
        for (name, path, text, uri) in remote {
            self.save_remote(name, path, text, uri, cx);
        }
        for path in written {
            self.rewatch_file(&path, cx);
        }
        if let Some(r) = self.active.remote.clone()
            && self.active.modified
            && !r.disconnected
            && let Some(conn) = self
                .multiplexer_clients
                .connections
                .get(&r.host_alias)
                .filter(|c| c.connected)
        {
            conn.handle
                .send(crate::multiplexer::protocol::ClientMsg::SaveBuffer {
                    buf_id: r.remote_buf_id,
                });
            saved += 1;
        } else if self.active.path.is_some()
            && self.active.modified
            && self
                .active_save_target()
                .is_some_and(|p| crate::save::changed_on_disk(&p))
        {
            failed.push(changed_on_disk_failure(&self.active.name));
        } else if self.active.path.is_some() && self.active.modified {
            // Async; reports its own failure (and restores `modified`) later.
            if self.active.grid.is_some() {
                self.grid_save(cx);
            } else {
                self.write_active_to_disk(cx);
            }
            saved += 1;
        }
        let mut message = match saved {
            0 => "No unsaved buffers".to_string(),
            1 => "Saved 1 buffer".to_string(),
            n => format!("Saved {n} buffers"),
        };
        if !failed.is_empty() {
            message.push_str(&format!("; {} failed: {}", failed.len(), failed.join("; ")));
        }
        self.echo(message, cx);
    }

    /// Write the active buffer to its file off the UI thread. Optimistically
    /// clears `modified`; restores it (and reports) if the write fails.
    ///
    /// The write is atomic and ordered per file (see [`crate::save`]): the
    /// ticket taken here, with the text snapshot, guarantees an older save
    /// still in flight can't land after this one.
    pub(in crate::editor) fn write_active_to_disk(&mut self, cx: &mut Context<Self>) {
        if self.active.grid.is_some() {
            self.grid_save(cx);
            return;
        }
        let Some(path) = self.active.path.clone() else {
            return;
        };
        // If this local Writer buffer contains any staged images under the
        // multiplexer uploads directory, relocate them beside `path` and
        // rewrite their Markdown links before writing the file.
        if self.is_prose() {
            let staged_root = self.multiplexer_uploads_dir();
            let asset_dir = cx
                .global::<crate::settings::Settings>()
                .prose_image_dir()
                .to_string();
            let text_now = self.active.buffer.full_text();
            let (updated, relocated) = crate::prose::image::relocate_staged_images_in_markdown(
                &text_now,
                &staged_root,
                &path,
                &asset_dir,
            );
            if !relocated.is_empty() {
                let len = self.active.buffer.len();
                self.edit(0..len, &updated);
                self.prose_sync_active();
            }
        }
        self.apply_active_save_hygiene(cx);
        // A hex buffer writes its bytes; everything else its text.
        let text = match self.active.hex.as_deref_mut() {
            Some(h) => {
                h.saved();
                h.data.bytes().to_vec()
            }
            None => self.active.buffer.full_text().into_bytes(),
        };
        let name = self.active.name.clone();
        let saved_id = self.active.id;
        let uri = document_uri(&self.active);
        self.active.modified = false;
        if crate::remote::is_remote(&path) {
            return self.save_remote(name, path, text, uri, cx);
        }
        let ticket = crate::save::ticket(&path);
        // Until the result is handled, a quit waits for this save.
        let pending = crate::save::begin_pending();
        let write_path = path.clone();
        let write = cx.background_executor().spawn(async move {
            let outcome = crate::save::write_sequenced(&ticket, &write_path, &text);
            (ticket, outcome)
        });
        cx.spawn(async move |this, cx| {
            let (ticket, result) = write.await;
            if result.is_err() {
                pending.failed();
            }
            this.update(cx, |editor, cx| match result {
                Ok(crate::save::SaveOutcome::Written) => {
                    editor.rewatch_file(&path, cx);
                    editor.multiplexer_host_on_buffer_updated(saved_id);
                    editor.echo(format!("Wrote {name}"), cx);
                    editor.lsp_did_save(&uri);
                    editor.run_hook("after-save-hook"); // Emacs after-save-hook
                }
                // A newer save of this file already landed and reported.
                Ok(crate::save::SaveOutcome::Superseded) => {}
                Err(err) => {
                    // Re-dirty the buffer that was SAVED (by its file), not
                    // whatever happens to be active now — and only if no newer
                    // save owns its state.
                    if crate::save::is_latest(&ticket) {
                        editor.mark_path_modified(&path);
                    }
                    editor.echo(format!("Save failed: {name}: {err}"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Re-arm the auto-revert watch on `path` after we saved it. An atomic save
    /// renames a new inode over the file; inode-based backends (inotify) drop
    /// the old watch with it, which would silently end auto-revert for this
    /// file. (Path-based FSEvents doesn't need it, but re-arming is harmless.)
    pub(in crate::editor) fn rewatch_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.fs.watched.remove(path) {
            return;
        }
        if let Some(debouncer) = self.fs.debouncer.as_mut() {
            let _ = debouncer.watcher().unwatch(path);
        }
        self.reconcile_watches(cx);
    }

    /// Mark whichever buffer visits `path` (active or not) as modified.
    fn mark_path_modified(&mut self, path: &Path) {
        if let Some(doc) = self.docs_mut().find(|d| d.path.as_deref() == Some(path)) {
            doc.modified = true;
            if let Some(h) = doc.hex.as_deref_mut() {
                h.data.forget_saved();
            }
        }
    }

    /// If the active buffer's language formats via LSP on save and a server is
    /// ready, trigger the format (the response's edits re-enter `save_buffer` to
    /// write). Returns whether a format was started.
    pub(in crate::editor) fn start_lsp_format_on_save(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(language) = self.active_language() else {
            return false;
        };
        if !self.lsp_format_on_save.contains(&language) {
            return false;
        }
        let uri = self.active_uri();
        let ready = self
            .servers
            .get(&language)
            .is_some_and(|s| s.ready && s.open.contains(&uri));
        if !ready {
            return false;
        }
        self.format_save_seq += 1;
        let token = self.format_save_seq;
        self.formatting_for_save.insert(uri.clone(), token);
        if !self.lsp_format_request(Some(token), cx) {
            self.formatting_for_save.remove(&uri);
            return false;
        }
        // A server that never answers must not wedge the save: after the
        // timeout, write this document unformatted (unless the response or a
        // server exit already completed this save — the token tells).
        let timer = cx.background_executor().timer(FORMAT_ON_SAVE_TIMEOUT);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |editor, cx| {
                if editor.finish_format_on_save(&uri, token, cx) {
                    editor.echo("Formatting timed out; saved unformatted", cx);
                }
            })
            .ok();
        })
        .detach();
        true
    }

    /// Run a hook's functions synchronously (blocking on the engine thread),
    /// applying each one's enqueued commands immediately. Used for
    /// `before-save-hook`, where a formatter must modify the buffer *before* the
    /// write. Async work a hook starts (e.g. an LSP request) still completes
    /// later — only the synchronous part is guaranteed done here.
    pub(in crate::editor) fn run_hook_blocking(&mut self, hook: &str, cx: &mut Context<Self>) {
        let Some(functions) = self.hooks.get(hook).filter(|f| !f.is_empty()).cloned() else {
            return;
        };
        for function in functions {
            self.publish_point();
            let (commands, error) = self.script.call_action_within(&function, SYNC_HOOK_TIMEOUT);
            for command in commands {
                self.apply_command(command, cx);
            }
            if let Some(error) = error {
                self.echo(format!("{hook}: {function}: {error}"), cx);
            }
        }
    }

    fn doc_has_unsaved_changes(d: &Document) -> bool {
        d.modified && !is_special_buffer_name(&d.name) && !is_terminal_doc(d)
    }

    pub fn any_modified(&self) -> bool {
        self.docs().any(Self::doc_has_unsaved_changes)
    }

    pub(in crate::editor) fn active_has_unsaved_changes(&self) -> bool {
        Self::doc_has_unsaved_changes(&self.active)
    }

    pub fn is_modified(&self) -> bool {
        self.active.modified
    }

    /// Handle an OS window-close request (the title-bar close button) and
    /// `C-x C-c`. If any buffer has unsaved changes, offer to save them first:
    /// `yes` saves all modified file buffers then quits, `no` quits discarding,
    /// `C-g` cancels. With nothing unsaved, quit straight away. Always returns
    /// `false` so the bare window-close is cancelled — quitting (`cx.quit()`)
    /// tears the whole app down rather than leaving a windowless process on
    /// macOS.
    pub fn confirm_quit(&mut self, cx: &mut Context<Self>) -> bool {
        self.confirm_quit_ex(false, cx)
    }

    /// The update pill's "relaunch into the staged build": the same unsaved-
    /// buffer prompt as a normal quit, relaunching only if the quit goes ahead
    /// (a cancelled prompt leaves no relaunch helper behind).
    pub fn confirm_quit_and_relaunch(&mut self, cx: &mut Context<Self>) {
        self.confirm_quit_ex(true, cx);
    }

    fn confirm_quit_ex(&mut self, relaunch: bool, cx: &mut Context<Self>) -> bool {
        // A fresh, user-initiated app quit: forget any earlier (cancelled)
        // quit's per-window answers so every dirty window is asked again.
        crate::workspace::begin_app_quit(relaunch, cx);
        self.prompt_quit_save(relaunch, cx);
        false
    }

    /// Ask (only if needed) whether to save this window's modified buffers as
    /// part of an app quit already in progress — the app-wide quit flow
    /// (`workspace::continue_app_quit`) calls this for each further dirty
    /// window without resetting the answers already given.
    pub fn prompt_quit_save(&mut self, relaunch: bool, cx: &mut Context<Self>) {
        if self.any_modified() {
            self.open_minibuffer(
                "Save modified buffers before quitting? (yes/no, C-g to cancel) ",
                MinibufferPurpose::QuitSave {
                    relaunch,
                    closing_window: false,
                },
                "",
                cx,
            );
        } else {
            self.finish_quit(relaunch, cx);
        }
    }

    /// The OS close button on a window with unsaved buffers while other windows
    /// stay open: the same save/discard/cancel prompt as a quit, but answering
    /// it closes just this window (see `workspace::quit_confirmed`). Returns
    /// `false` so the bare close is cancelled until the prompt resolves.
    pub fn confirm_close_window(&mut self, cx: &mut Context<Self>) -> bool {
        crate::workspace::begin_window_close(cx.entity_id(), cx);
        self.open_minibuffer(
            "Save modified buffers before closing this window? (yes/no, C-g to cancel) ",
            MinibufferPurpose::QuitSave {
                relaunch: false,
                closing_window: true,
            },
            "",
            cx,
        );
        false
    }

    /// The per-window part of quitting: publish session state and run
    /// `kill-emacs-hook` synchronously (savehist / desktop), without quitting.
    /// The app-wide quit flow runs this for every window before `cx.quit()`,
    /// and `cx.on_app_quit` calls it as a backstop for OS-initiated quits;
    /// guarded by `quit_prepared` so it runs at most once.
    pub fn prepare_quit(&mut self, cx: &mut Context<Self>) {
        if self.quit_prepared {
            return;
        }
        self.quit_prepared = true;
        self.publish_session();
        self.run_hook_blocking("kill-emacs-hook", cx);
    }

    /// Names of the buffers [`any_modified`](Self::any_modified) counts as
    /// unsaved, active first.
    pub(in crate::editor) fn modified_buffer_names(&self) -> Vec<String> {
        self.docs()
            .filter(|d| Self::doc_has_unsaved_changes(d))
            .map(|d| d.name.clone())
            .collect()
    }

    /// This window is cleared to quit (the user has confirmed, or nothing was
    /// unsaved). This window's answer is handed to the app-wide quit flow
    /// (`workspace::quit_confirmed`, deferred so no entity is mid-update): it
    /// either closes just this window (a close-button prompt), or moves on to
    /// the next window with unsaved buffers, and only once every window is
    /// resolved runs each window's `kill-emacs-hook` and quits — so another
    /// window's edits are never discarded unasked. With `relaunch`, the helper
    /// that reopens the staged update is spawned there, at the very end; if
    /// that fails the app stays running and says so.
    pub(in crate::editor) fn finish_quit(&mut self, relaunch: bool, cx: &mut Context<Self>) {
        self.release_locks(cx);
        let id = cx.entity_id();
        cx.defer(move |cx| crate::workspace::quit_confirmed(id, relaunch, cx));
    }

    /// Write every modified, file-visiting buffer (active + inactive) to disk
    /// synchronously. Used on quit, so writes are blocking (no UI to keep
    /// responsive) and skip the async format-on-save path. Buffers not visiting
    /// a file (e.g. `*scratch*`) can't be saved and are left untouched.
    ///
    /// Returns whether every write succeeded; failed buffers keep `modified` set
    /// and are reported in the echo area, so the quit path can abort rather than
    /// silently discard the changes. With `check_disk`, a file changed on disk
    /// since its buffer read it counts as failed rather than being overwritten.
    pub(in crate::editor) fn save_all_modified(
        &mut self,
        check_disk: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.grid_commit_pending(cx);
        // Workbooks with several sheets save whole, once each.
        let mut failed: Vec<String> = self.grid_save_modified_books(check_disk);
        let conflicts = |path: &Path| check_disk && crate::save::changed_on_disk(path);
        // A modified grid with no file of its own (a sheet of a workbook, an
        // imported table) can't be saved here: say so rather than quit and
        // lose it.
        for doc in self.docs() {
            if doc.modified && doc.path.is_none() && doc.grid.is_some() {
                failed.push(format!(
                    "{}: no file to save to (save it with :w)",
                    doc.name
                ));
            }
        }
        for doc in std::iter::once(&mut self.active).chain(self.inactive.iter_mut()) {
            if doc.modified
                && let Some(path) = doc.path.clone()
            {
                if conflicts(&path) {
                    failed.push(changed_on_disk_failure(&doc.name));
                    continue;
                }
                match doc
                    .save_bytes()
                    .and_then(|b| crate::save::write_now(&path, &b))
                {
                    Ok(()) => doc.mark_saved(),
                    Err(err) => failed.push(format!("{}: {err}", doc.name)),
                }
            }
        }
        if failed.is_empty() {
            true
        } else {
            self.echo(format!("Save failed — {}", failed.join("; ")), cx);
            false
        }
    }

    /// Write the active buffer to its file synchronously — the quit path
    /// (`:wq` / `:x`), where the write must complete before `cx.quit()` tears
    /// the app down (the async `write_active_to_disk` would be cancelled
    /// mid-flight). Runs the synchronous `before-save-hook` but, like
    /// [`save_all_modified`](Self::save_all_modified), skips the async LSP
    /// format-on-save. Returns whether the buffer is now safely on disk. With
    /// `check_disk`, refuses to overwrite a file changed on disk since it was
    /// read (`:wq`; `:wq!` overwrites).
    pub(in crate::editor) fn save_active_sync(
        &mut self,
        check_disk: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !check_disk && let Some(path) = self.active_save_target() {
            crate::save::allow_overwrite(&path);
        }
        if check_disk
            && self
                .active_save_target()
                .is_some_and(|p| crate::save::changed_on_disk(&p))
        {
            let message = changed_on_disk_failure(&self.active.name);
            self.echo(format!("Not saved — {message} (! overwrites)"), cx);
            return false;
        }
        if let Some(book) = self.active_book()
            && book.borrow().saves_whole(self.active.path.is_some())
        {
            self.grid_commit_pending(cx);
            let failed = self.grid_save_modified_books(false);
            if !failed.is_empty() {
                self.echo(format!("Save failed — {}", failed.join("; ")), cx);
            }
            return failed.is_empty() && !self.active.modified;
        }
        let Some(path) = self.active.path.clone() else {
            self.echo("Buffer is not visiting a file", cx);
            return false;
        };
        self.run_hook_blocking("before-save-hook", cx);
        self.grid_commit_pending(cx);
        match self
            .active
            .save_bytes()
            .and_then(|b| crate::save::write_now(&path, &b))
        {
            Ok(()) => {
                self.active.mark_saved();
                let saved_id = self.active.id;
                self.multiplexer_host_on_buffer_updated(saved_id);
                self.echo(format!("Wrote {}", self.active.name), cx);
                let uri = document_uri(&self.active);
                self.lsp_did_save(&uri);
                self.run_hook("after-save-hook");
                true
            }
            Err(err) => {
                self.echo(format!("Save failed: {err}"), cx);
                false
            }
        }
    }

    /// Whether `name` can be saved directly to disk without prompting for a new
    /// file path (used by the close-confirmation command palette).
    pub(in crate::editor) fn doc_can_save_directly(&self, name: &str) -> bool {
        let Some(doc) = self.doc(name) else {
            return false;
        };
        if doc.path.is_some() {
            return true;
        }
        doc.grid
            .as_ref()
            .and_then(|g| g.xlsx.book.as_ref())
            .is_some_and(|b| b.borrow().saves_whole(false))
    }

    /// Synchronously save a single named buffer (active or inactive) to disk.
    /// Used by the "Save and Close" action in the close-confirmation palette.
    pub(in crate::editor) fn save_buffer_named_sync(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active.name == name {
            let saved = self.save_active_sync(true, cx);
            if saved {
                self.reconcile_locks(cx);
            }
            return saved;
        }
        let Some(idx) = self.inactive.iter().position(|d| d.name == name) else {
            return false;
        };
        if let Some(book) = self.inactive[idx]
            .grid
            .as_ref()
            .and_then(|g| g.xlsx.book.clone())
            && book.borrow().saves_whole(self.inactive[idx].path.is_some())
        {
            self.grid_commit_pending(cx);
            let failed = self.grid_save_modified_books(true);
            if !failed.is_empty() {
                self.echo(format!("Save failed — {}", failed.join("; ")), cx);
            }
            let saved = failed.is_empty() && !self.inactive[idx].modified;
            if saved {
                self.reconcile_locks(cx);
            }
            return saved;
        }
        let Some(path) = self.inactive[idx].path.clone() else {
            self.echo(format!("{name}: buffer is not visiting a file"), cx);
            return false;
        };
        if crate::save::changed_on_disk(&path) {
            let message = changed_on_disk_failure(name);
            self.echo(format!("Not saved — {message}"), cx);
            return false;
        }
        match self.inactive[idx]
            .save_bytes()
            .and_then(|b| crate::save::write_now(&path, &b))
        {
            Ok(()) => {
                self.inactive[idx].mark_saved();
                let saved_id = self.inactive[idx].id;
                let uri = document_uri(&self.inactive[idx]);
                self.multiplexer_host_on_buffer_updated(saved_id);
                self.echo(format!("Wrote {name}"), cx);
                self.lsp_did_save(&uri);
                self.reconcile_locks(cx);
                true
            }
            Err(err) => {
                self.echo(format!("Save failed: {err}"), cx);
                false
            }
        }
    }

    /// Does killing the active buffer need a confirm? See [`doc_needs_kill_confirm`].
    fn kill_needs_confirm(&self) -> bool {
        doc_needs_kill_confirm(&self.active)
    }

    /// `(kill-buffer-named name)` from Scheme — ibuffer's `d`/`x`, helm's "Kill
    /// buffer", packages: the same unsaved-changes guard as `C-x k`, for any
    /// buffer rather than just the active one. Internal callers that discard on
    /// purpose (a grid cell popup, a deleted sheet) use [`Self::kill_buffer_named`].
    pub(in crate::editor) fn kill_buffer_named_confirming(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if self.doc(name).is_some_and(doc_needs_kill_confirm) {
            self.open_confirm(
                &format!("Buffer {name} modified; kill anyway?"),
                PendingAction::KillBuffer(name.to_string()),
                cx,
            );
        } else {
            self.kill_buffer_named(name, cx);
        }
    }

    /// `(kill-buffer-and-window-named name)` from Scheme: kill `name` (confirming
    /// first if it has unsaved file/grid changes) and close any split pane(s)
    /// displaying it (when another pane remains in that workspace tab).
    pub(in crate::editor) fn kill_buffer_and_window_named_confirming(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if self.doc(name).is_some_and(doc_needs_kill_confirm) {
            self.open_confirm(
                &format!("Buffer {name} modified; kill anyway?"),
                PendingAction::KillBufferAndWindowNamed(name.to_string()),
                cx,
            );
        } else {
            self.kill_buffer_and_window_named(name, cx);
        }
    }

    /// Kill `name` outright and close any split pane(s) displaying it. When
    /// `name` is the active buffer, cascades cleanly (collapsing the pane,
    /// closing the tab group, or closing the window / Macros) instead of
    /// dropping into `*scratch*` or `*Messages*`.
    pub(in crate::editor) fn kill_buffer_and_window_named(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.has_buffer(name) {
            return;
        }
        self.close_panes_showing_buffer(name, cx);
        if name == self.active.name {
            self.close_active_buffer_cascade(cx);
        } else {
            self.close_empty_panes_showing_buffer(name);
            self.kill_buffer_named(name, cx);
            self.sync_tab_groups();
        }
    }

    /// Close the current Macros window when other windows remain open, or quit
    /// Macros when this is the last window — running the standard save-changes
    /// confirmation flow if any remaining buffer is modified.
    pub(in crate::editor) fn close_window_or_quit(&mut self, cx: &mut Context<Self>) {
        if crate::workspace::workspace_window_count(cx) <= 1 {
            self.confirm_quit(cx);
        } else if self.any_modified() {
            self.confirm_close_window(cx);
        } else {
            crate::workspace::begin_window_close(cx.entity_id(), cx);
            self.finish_quit(false, cx);
        }
    }

    /// Whether an unattached real (`Primary`) buffer exists on the active
    /// workspace's host domain (not currently shown in any other pane).
    pub(in crate::editor) fn has_unattached_real_buffer_on_active_host(
        &self,
        exclude_pane: Option<usize>,
    ) -> bool {
        let active_ws_host = self
            .active_workspace_host()
            .remote_alias()
            .map(str::to_string);
        self.inactive.iter().any(|doc| {
            doc.remote.as_deref().map(|r| r.host_alias.as_str()) == active_ws_host.as_deref()
                && Self::is_real_buffer_doc(doc)
                && !self.buffer_in_any_other_pane(exclude_pane, &doc.name)
        })
    }

    /// `C-x k` / pane close: kill the active buffer (confirming first if it's a
    /// modified file/grid buffer), then reveal the pane's previous real buffer,
    /// collapse the split pane, close the tab group, or close Macros rather
    /// than dropping into `*scratch*` / `*Messages*`.
    pub(in crate::editor) fn kill_buffer(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.selected_pane;
        let has_pane_prev = !super::super::panes::is_dired_file_tree_doc(&self.active)
            && self.pane_previous_buffer(pane_id).is_some();
        if self.kill_needs_confirm() {
            let name = self.active.name.clone();
            let action = if has_pane_prev {
                PendingAction::KillBuffer(name)
            } else if self.layout.leaves().len() >= 2 {
                PendingAction::KillBufferAndWindow(name)
            } else {
                PendingAction::CloseActiveBuffer(name)
            };
            self.open_confirm("Buffer modified; kill anyway?", action, cx);
        } else {
            self.close_active_buffer_cascade(cx);
        }
    }

    /// Kill the active buffer *and* close its window (Emacs `kill-buffer-and-
    /// window`), confirming first if it's a modified file buffer. With a sole
    /// window, cascades to closing the tab group or Macros instead of stranding
    /// the pane on `*scratch*` / `*Messages*`.
    pub(in crate::editor) fn kill_buffer_and_window(&mut self, cx: &mut Context<Self>) {
        if self.kill_needs_confirm() {
            self.open_confirm(
                "Buffer modified; kill anyway?",
                PendingAction::KillBufferAndWindow(self.active.name.clone()),
                cx,
            );
        } else {
            self.kill_active_buffer_and_window_unconfirmed(cx);
        }
    }

    /// Unconfirmed body of [`Self::kill_buffer_and_window`]: always collapses a
    /// split pane even if the pane has previous history; on a sole pane, runs
    /// the normal close cascade (tab group → window / Macros).
    pub(in crate::editor) fn kill_active_buffer_and_window_unconfirmed(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.layout.leaves().len() >= 2 {
            let killed = self.active.name.clone();
            let pane_id = self.selected_pane;
            self.close_pane_if_not_sole(pane_id, cx);
            if self.active.name == killed {
                self.close_active_buffer_cascade(cx);
                return;
            }
            self.close_empty_panes_showing_buffer(&killed);
            if !matches!(killed.as_str(), "*scratch*" | "*Messages*") && self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
        } else {
            self.close_active_buffer_cascade(cx);
        }
    }

    pub(in crate::editor) fn kill_active_buffer(&mut self, cx: &mut Context<Self>) {
        let killed = self.active.name.clone();
        // `didClose` it — which also discards any pending full-sync for it, so
        // the replacement's text is never flushed under the killed URI (this
        // path swaps buffers without `snapshot_active`'s flush).
        let killed_id = self.active.id;
        let killed_uri = document_uri(&self.active);
        let killed_active_remote = self.active.remote.clone();
        self.lsp_close_document(&killed_uri);
        super::server::server_buffer_killed(self.active.path.as_deref());
        self.multiplexer_host_on_buffer_removed(killed_id);
        if let Some(remote) = killed_active_remote {
            self.multiplexer_client_cleanup_remote(killed_id, &remote);
        }
        // Prefer the most recent live buffer previously shown in this pane
        // (within the active workspace's host domain and not already shown in
        // another pane), then an inactive buffer on the same host, else for a
        // local workspace a fresh `*scratch*` (or for an empty remote workspace
        // return cleanly to the preferred local workspace).
        let selected_pane = self.selected_pane;
        let active_ws_host = self
            .active_workspace_host()
            .remote_alias()
            .map(str::to_string);
        let matches_host = |doc: &Document| {
            doc.remote.as_deref().map(|r| r.host_alias.as_str()) == active_ws_host.as_deref()
        };
        let replacement_idx = self
            .pane_previous_buffer(selected_pane)
            .and_then(|name| self.inactive_index(&name))
            .or_else(|| {
                // Prefer an unattached real buffer not displayed in any other
                // pane so killing a buffer does not jump to `*Messages*` or
                // `*scratch*` when another real buffer is open.
                self.inactive.iter().rposition(|doc| {
                    matches_host(doc)
                        && Self::is_real_buffer_doc(doc)
                        && !self.buffer_in_any_other_pane(Some(selected_pane), &doc.name)
                })
            })
            .or_else(|| {
                // Prefer an unattached buffer not displayed in any other pane
                // (neither in this tab group nor in another tab group).
                self.inactive.iter().rposition(|doc| {
                    matches_host(doc)
                        && !self.buffer_in_any_other_pane(Some(selected_pane), &doc.name)
                })
            })
            .or_else(|| {
                self.inactive.iter().rposition(|doc| {
                    matches_host(doc)
                        && !self
                            .panes
                            .iter()
                            .any(|p| p.id != selected_pane && p.buffer == doc.name)
                })
            })
            .or_else(|| self.inactive.iter().rposition(matches_host));

        let (replacement, created_scratch) = if let Some(idx) = replacement_idx {
            (self.inactive.remove(idx), false)
        } else if active_ws_host.is_some()
            && let Some(local_ws_id) = self.preferred_local_workspace_id()
            && let Some(local_idx) = self.workspace_tabs.iter().position(|w| w.id == local_ws_id)
        {
            // Last open proxy buffer on this remote workspace was killed:
            // switch cleanly back to the local workspace and drop the empty
            // remote workspace tab instead of putting `*scratch*` inside it.
            let dead_ws_idx = self.active_workspace_idx;
            self.swap_workspace_tab_state(local_idx);
            self.workspace_tabs.remove(dead_ws_idx);
            if dead_ws_idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            let target_local_name = self
                .pane(self.selected_pane)
                .map(|p| p.buffer.clone())
                .unwrap_or_default();
            let local_idx_in_inactive = self
                .inactive_index(&target_local_name)
                .filter(|&i| self.inactive[i].remote.is_none())
                .or_else(|| self.inactive.iter().rposition(|d| d.remote.is_none()));
            if let Some(i) = local_idx_in_inactive {
                (self.inactive.remove(i), false)
            } else {
                (make_document("*scratch*".to_string(), None, ""), true)
            }
        } else {
            (make_document("*scratch*".to_string(), None, ""), true)
        };
        let replacement_id = replacement.id;
        self.install_active(replacement);
        self.workspace_tabs[self.active_workspace_idx].show_non_primary = false;
        if created_scratch {
            self.multiplexer_host_on_buffer_added(replacement_id);
        }
        // `install_active` re-pointed only the selected window; every other
        // window that showed the killed buffer follows its own history or the
        // replacement instead of keeping a dangling name (which selecting it
        // would later resurrect as an empty buffer).
        let shown = self.active.name.clone();
        let point = self.point();
        self.repoint_panes_showing(&killed, &shown, point);
        self.forget_pane_history(&killed);
        self.drop_terminal_for_buffer(&killed);
        // The revealed buffer was activated: its mode hooks (a fresh
        // `*scratch*`'s first) and the switch hooks fire, as for any switch.
        self.after_activation(false, cx);
        self.echo(format!("Killed {killed}"), cx);
        self.reconcile_watches(cx); // stop watching the killed buffer's file
    }

    /// Point every window showing the (killed) buffer `from` at its own most
    /// recent live previous buffer (not shown in another pane), or else at
    /// `fallback_buffer` with `fallback_point` and scrolled to the top.
    fn repoint_panes_showing(&mut self, from: &str, fallback_buffer: &str, fallback_point: usize) {
        let pane_ids: Vec<usize> = self
            .panes
            .iter()
            .filter(|p| p.buffer == from)
            .map(|p| p.id)
            .collect();
        for id in pane_ids {
            let (target, point) = match self.pane_previous_buffer(id) {
                Some(prev) => {
                    let pt = self.doc(&prev).map_or(0, |d| d.selected_range.end);
                    (prev, pt)
                }
                None => (fallback_buffer.to_string(), fallback_point),
            };
            if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) {
                pane.buffer = target;
                pane.history.retain(|b| b != &pane.buffer && b != from);
                pane.point = point;
                pane.scroll = px(0.0);
                pane.ephemeral_initial = false;
            }
        }

        // Also repoint any panes in inactive workspace tab groups so no tab
        // group retains a dangling reference to the killed buffer (staying
        // strictly within each workspace tab's host domain).
        let mut idx = 0;
        while idx < self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                idx += 1;
                continue;
            }
            let ws_host = self.workspace_tabs[idx]
                .host
                .remote_alias()
                .map(str::to_string);
            let matching_ids: Vec<usize> = self.workspace_tabs[idx]
                .panes
                .iter()
                .filter(|p| p.buffer == from)
                .map(|p| p.id)
                .collect();
            let mut dead_panes: Vec<usize> = Vec::new();
            for id in matching_ids {
                let prev = {
                    let ws_panes = &self.workspace_tabs[idx].panes;
                    ws_panes.iter().find(|p| p.id == id).and_then(|p| {
                        p.history
                            .iter()
                            .rev()
                            .find(|name| {
                                **name != from
                                    && self.doc(name).is_some_and(|d| {
                                        d.remote.as_deref().map(|r| r.host_alias.as_str())
                                            == ws_host.as_deref()
                                            && Self::is_real_buffer_doc(d)
                                    })
                                    && !ws_panes
                                        .iter()
                                        .any(|other| other.id != id && other.buffer == **name)
                            })
                            .cloned()
                    })
                };
                let replacement = match prev {
                    Some(prev) => {
                        let pt = self.doc(&prev).map_or(0, |d| d.selected_range.end);
                        Some((prev, pt))
                    }
                    None => {
                        let fallback_matches = self.doc(fallback_buffer).is_some_and(|d| {
                            d.remote.as_deref().map(|r| r.host_alias.as_str()) == ws_host.as_deref()
                                && Self::is_real_buffer_doc(d)
                        });
                        if fallback_matches {
                            Some((fallback_buffer.to_string(), fallback_point))
                        } else {
                            self.docs()
                                .find(|d| {
                                    d.name != from
                                        && d.remote.as_deref().map(|r| r.host_alias.as_str())
                                            == ws_host.as_deref()
                                        && Self::is_real_buffer_doc(d)
                                })
                                .map(|d| (d.name.clone(), d.selected_range.end))
                        }
                    }
                };
                if let Some((target, point)) = replacement {
                    if let Some(pane) = self.workspace_tabs[idx]
                        .panes
                        .iter_mut()
                        .find(|p| p.id == id)
                    {
                        pane.buffer = target;
                        pane.history.retain(|b| b != &pane.buffer && b != from);
                        pane.point = point;
                        pane.scroll = px(0.0);
                        pane.ephemeral_initial = false;
                    }
                } else {
                    dead_panes.push(id);
                }
            }
            if !dead_panes.is_empty() && self.remove_inactive_workspace_panes(idx, &dead_panes) {
                continue;
            }
            idx += 1;
        }
    }

    /// Shut down and forget any embedded terminal backing buffer `name` (its
    /// `Drop` closes the PTY and ends the event-loop thread), and terminate any
    /// `make-process` child bound to it via `set-process-buffer`.
    pub(in crate::editor) fn drop_terminal_for_buffer(&mut self, name: &str) {
        self.kill_processes_for_buffer(name);
        if let Some(id) = self
            .terminals
            .values()
            .find(|t| t.buffer_name == name)
            .map(|t| t.id)
        {
            if let Some(term) = self.terminals.remove(&id) {
                self.retired_term_images
                    .extend(term.take_all_cached_images());
            }
            self.terminal_geom.remove(&id);
            self.terminal_activity_timers.remove(&id);
            self.terminal_animation_timers.remove(&id);
            if self.terminal_drag == Some(id) {
                self.terminal_drag = None;
            }
            if self
                .terminal_click_origin
                .is_some_and(|(tid, _, _)| tid == id)
            {
                self.terminal_click_origin = None;
            }
            if self.terminal_mouse_button.is_some_and(|(tid, _)| tid == id) {
                self.terminal_mouse_button = None;
            }
            if self.last_focused_terminal == Some(id) {
                self.last_focused_terminal = None;
            }
            if self
                .terminal_search
                .as_ref()
                .is_some_and(|s| s.term_id == id)
            {
                self.terminal_search = None;
            }
            if self
                .terminal_hover
                .as_ref()
                .is_some_and(|h| h.term_id == id)
            {
                self.terminal_hover = None;
            }
        }
    }

    /// Kill a buffer by name: the active one (via the normal path), or just drop
    /// an inactive [`Document`] (ibuffer/dired). Last buffer stays as scratch.
    /// Kill `name` outright, unsaved changes and all (see
    /// [`Self::kill_buffer_named_confirming`] for the guarded path).
    pub(in crate::editor) fn kill_buffer_named(&mut self, name: &str, cx: &mut Context<Self>) {
        self.kill_buffer_named_inner(name, true, cx);
    }

    /// Like [`Self::kill_buffer_named`], without echoing `"Killed {name}"` (for
    /// batch operations like "Close Other Buffers" that emit a single summary
    /// message instead of logging every kill to `*Messages*`).
    pub(in crate::editor) fn kill_buffer_named_quiet(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        self.kill_buffer_named_inner(name, false, cx);
    }

    fn kill_buffer_named_inner(&mut self, name: &str, echo: bool, cx: &mut Context<Self>) {
        if name == self.active.name {
            self.kill_active_buffer(cx);
        } else if let Some(idx) = self.inactive_index(name) {
            let doc = self.inactive.remove(idx);
            self.multiplexer_host_on_buffer_removed(doc.id);
            self.multiplexer_client_on_buffer_killed(&doc);
            super::server::server_buffer_killed(doc.path.as_deref());
            self.end_redirect_to(name);
            self.lsp_close_document(&document_uri(&doc));
            // Non-selected windows that showed it switch to their own most
            // recent live previous buffer, or else the most recent non-internal
            // other buffer (skipping auto-created `*Messages*` / placeholders)
            // or the active buffer rather than keep a dangling name.
            let is_real_buffer = |d: &Document| {
                !matches!(
                    super::titlebar_menu::doc_tab_tier(d),
                    super::titlebar_menu::BufferTabTier::Internal
                        | super::titlebar_menu::BufferTabTier::Placeholder
                )
            };
            let (shown, point) = self
                .inactive
                .iter()
                .rev()
                .find(|d| is_real_buffer(d))
                .map(|d| (d.name.clone(), d.selected_range.end))
                .or_else(|| {
                    is_real_buffer(&self.active).then(|| (self.active.name.clone(), self.point()))
                })
                .or_else(|| {
                    self.inactive
                        .last()
                        .map(|d| (d.name.clone(), d.selected_range.end))
                })
                .unwrap_or_else(|| (self.active.name.clone(), self.point()));
            self.repoint_panes_showing(name, &shown, point);
            self.forget_pane_history(name);
            self.drop_terminal_for_buffer(name);
            self.sync_buffers();
            if echo {
                self.echo(format!("Killed {name}"), cx);
            }
            self.reconcile_watches(cx); // stop watching the killed buffer's file
        }
    }

    /// `old` was moved to `new` on disk (a dired rename): every buffer visiting
    /// `old`, or a file under it when it's a directory, now visits the matching
    /// path under `new`, so saving writes there rather than resurrecting the old
    /// file. Buffer names are kept (Scheme state is keyed by them — see
    /// [`Self::unique_buffer_name`]). Language servers forget the old URIs; the
    /// active buffer reopens under its new one, the rest when next shown.
    pub(in crate::editor) fn retarget_file_buffers(
        &mut self,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) {
        let old = PathBuf::from(crate::util::expand_tilde(old.trim_end_matches('/')));
        let new = PathBuf::from(crate::util::expand_tilde(new.trim_end_matches('/')));
        if old.as_os_str().is_empty() || new.as_os_str().is_empty() {
            return; // "" (or "/") would otherwise match every buffer
        }
        let mut moved = Vec::new();
        for doc in self.docs_mut() {
            let Some(rest) = doc.path.as_deref().and_then(|p| p.strip_prefix(&old).ok()) else {
                continue;
            };
            let target = if rest.as_os_str().is_empty() {
                new.clone()
            } else {
                new.join(rest)
            };
            moved.push(document_uri(doc));
            doc.path = Some(target);
        }
        if moved.is_empty() {
            return;
        }
        for uri in &moved {
            self.lsp_close_document(uri);
        }
        if let Some(language) = self.active_language() {
            self.lsp_open_active(&language);
        }
        self.sync_buffers();
        self.reconcile_watches(cx);
        cx.notify();
    }

    /// Whether `doc` is a real user-facing buffer (`Primary` tab tier: files,
    /// unnamed buffers, grids, hex buffers, terminals, and first-class tools),
    /// excluding internal/plumbing (`*scratch*`, `*Messages*`), companion
    /// (`*Help*`, `*compilation*`, `*dired-sidebar*`, etc.), and disposable
    /// placeholder (`*welcome*`) buffers.
    pub(in crate::editor) fn is_real_buffer_doc(doc: &Document) -> bool {
        super::titlebar_menu::doc_tab_tier(doc) == super::titlebar_menu::BufferTabTier::Primary
    }

    /// Whether this editor has any real buffer open (active or inactive).
    pub(crate) fn has_any_real_buffer(&self) -> bool {
        self.docs().any(Self::is_real_buffer_doc)
    }

    /// Whether another real buffer (besides `self.active`) is open anywhere in
    /// Macros — either in this editor's inactive buffers or in another open
    /// [`crate::workspace::Workspace`] window.
    pub(in crate::editor) fn has_other_real_buffer(&self, cx: &Context<Self>) -> bool {
        self.inactive.iter().any(Self::is_real_buffer_doc)
            || crate::workspace::other_window_has_real_buffer(cx.entity_id(), cx)
    }

    /// `C-x C-c` / `cmd-q`: quit, offering to save first if any buffer is
    /// unsaved (same save/discard/cancel prompt as the title-bar close button).
    pub(in crate::editor) fn quit(&mut self, cx: &mut Context<Self>) {
        self.confirm_quit(cx);
    }
}
