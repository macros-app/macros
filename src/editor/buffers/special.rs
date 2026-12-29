//! Special (read-only, program-generated) buffers, ediff, org fontify, and yasnippet.

use std::collections::HashMap;

use gpui::{Context, SharedString, px};

use crate::buffer::Buffer;

use super::super::*;
use super::*;

impl Editor {
    // --- Special (read-only, program-generated) buffers & transients ------

    /// Render `text` into the read-only buffer `name` (major mode `mode`). If the
    /// buffer is already on screen — the active buffer, or shown in another pane
    /// (e.g. a *compilation* window) — it refreshes in place wherever it lives,
    /// preserving the point line and NOT stealing focus (magit's revert-and-keep-
    /// position). Only when it isn't shown anywhere does it switch the selected
    /// window to it.
    pub(in crate::editor) fn render_buffer(
        &mut self,
        name: String,
        mode: String,
        text: String,
        line_faces: Vec<(usize, String)>,
        cx: &mut Context<Self>,
    ) {
        // Shown somewhere (active pane or another window): refresh it in place via
        // the quiet path, which never changes focus.
        if self.panes.iter().any(|p| p.buffer == name) {
            self.render_buffer_quiet(name, mode, text, line_faces, cx);
            return;
        }
        let faces: HashMap<usize, SharedString> = line_faces
            .into_iter()
            .map(|(line, face)| (line, SharedString::from(face)))
            .collect();
        // Not shown anywhere: switch the selected window to a fresh buffer.
        let current = self.snapshot_active();
        // Replace any stale buffer of the same name, preserving explicit
        // per-buffer icon / tab-tier overrides, then install fresh.
        let mut preserved_tab_icon: Option<String> = None;
        let mut preserved_tab_tier: Option<crate::tab_icons::PluginTabTier> = None;
        let replaced_ids: Vec<_> = self
            .inactive
            .iter()
            .filter(|d| d.name == name)
            .map(|d| {
                if preserved_tab_icon.is_none() {
                    preserved_tab_icon = d.tab_icon.clone();
                }
                if preserved_tab_tier.is_none() {
                    preserved_tab_tier = d.tab_tier;
                }
                d.id
            })
            .collect();
        for old_id in replaced_ids {
            self.multiplexer_host_on_buffer_removed(old_id);
        }
        self.inactive.retain(|d| d.name != name);
        self.inactive.push(current);
        let mut doc = make_special_document(name, &mode, &text);
        doc.tab_icon = preserved_tab_icon;
        doc.tab_tier = preserved_tab_tier;
        self.install_active(doc);
        if self.local_workspace_tab_count() >= 2 && self.active_workspace_host().is_local() {
            let tier = super::super::titlebar_menu::doc_tab_tier(&self.active);
            self.workspace_tabs[self.active_workspace_idx].show_non_primary = !matches!(
                tier,
                super::super::titlebar_menu::BufferTabTier::Primary
                    | super::super::titlebar_menu::BufferTabTier::Placeholder
            );
        }
        self.active.line_faces = faces;
        self.move_to(0, cx);
        self.active.modified = false;
        let new_id = self.active.id;
        self.multiplexer_host_on_buffer_added(new_id);
        cx.notify();
    }

    /// Like [`render_buffer`](Self::render_buffer), but never switches buffers or
    /// moves focus: it refreshes the named buffer *wherever it already lives* —
    /// in place if it's active, or in its inactive [`Document`] (the dired-sidebar/dired
    /// sidebar pane) otherwise — and no-ops if the buffer isn't shown at all. This
    /// is the auto-refresh path (a watched directory changed on disk), so a passive
    /// FS event never yanks the user out of the buffer they're editing. Icon/overlay
    /// commands later in the same batch are redirected to the sidebar via
    /// [`render_redirect`](Self::render_redirect).
    pub(in crate::editor) fn render_buffer_quiet(
        &mut self,
        name: String,
        mode: String,
        text: String,
        line_faces: Vec<(usize, String)>,
        cx: &mut Context<Self>,
    ) {
        let faces: HashMap<usize, SharedString> = line_faces
            .into_iter()
            .map(|(line, face)| (line, SharedString::from(face)))
            .collect();
        if self.active.name == name {
            // Active: identical to the in-place branch of `render_buffer`.
            self.active.line_icons.clear();
            self.active.line_images.clear();
            let line = self.active.buffer.line_index_at_byte(self.point());
            // A refresh keeps the view where the user left it: restoring point's
            // line must not scroll back to point (they may have wheel-scrolled
            // away from it, which leaves point off-screen on purpose).
            let scroll = self.active.scroll_offset;
            // New text: a keyboard selection's range means nothing in it.
            if self.special_selecting() {
                self.special_select_drop();
                self.active.mark_active = false;
            }
            self.active.buffer = Buffer::new(&text);
            // The old undo records address the replaced text; replaying one
            // against the new text corrupts it (or panics). Start fresh.
            self.active.reset_undo();
            self.undo_grouping.boundary();
            self.active.line_faces = faces;
            self.lines.clear();
            let last = self.active.buffer.line_count().saturating_sub(1);
            let offset = self.active.buffer.line_range(line.min(last)).start;
            self.move_to(offset, cx);
            self.cursor_follow_pending = false;
            let max = self.max_scroll_offset(f32::from(self.viewport_height));
            self.active.scroll_offset = px(f32::from(scroll).clamp(0.0, max.max(0.0)));
            self.active.modified = false;
            self.render_redirect = None;
            let id = self.active.id;
            self.multiplexer_host_on_doc_replaced(id);
        } else if let Some(idx) = self.inactive_index(&name) {
            // Shown in a non-selected pane: rebuild that inactive buffer in place,
            // keeping the viewing pane's cursor on the same line (clamped).
            let viewing_point = self
                .panes
                .iter()
                .find(|p| p.buffer == name)
                .map(|p| p.point);
            let doc = &mut self.inactive[idx];
            let old_line = viewing_point
                .map(|pt| doc.buffer.line_index_at_byte(pt.min(doc.buffer.len())))
                .unwrap_or(0);
            doc.buffer = Buffer::new(&text);
            doc.reset_undo(); // see the active branch above
            doc.line_faces = faces;
            doc.line_icons.clear();
            doc.line_images.clear();
            doc.overlays = Overlays::default();
            doc.modified = false;
            doc.special = Some(mode);
            let last = doc.buffer.line_count().saturating_sub(1);
            let offset = doc.buffer.line_range(old_line.min(last)).start;
            let new_len = doc.buffer.len();
            for pane in self.panes.iter_mut().filter(|p| p.buffer == name) {
                pane.point = offset.min(new_len);
            }
            let doc_id = self.inactive[idx].id;
            self.render_redirect = Some(name);
            self.multiplexer_host_on_doc_replaced(doc_id);
            cx.notify();
        } else {
            // Not shown anywhere -> suppress subsequent decoration/image commands
            // in this same Scheme batch so they don't land on the active buffer.
            self.script_batch_stale = true;
        }
    }

    /// Append `text` to the end of buffer `name` (creating it if needed) and
    /// switch to it — an output-buffer primitive (Emacs `append-to-buffer`).
    /// Unlike `render-buffer`, the target is a normal editable buffer.
    pub(in crate::editor) fn append_to_buffer(
        &mut self,
        name: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.active.name != name {
            // If the buffer is displayed in another (non-selected) window, append
            // there in place — output flows into the buffer's own window without
            // yanking focus away from what the user is editing (e.g. a streaming
            // *compilation* pane). Mirrors `render_buffer`'s follow-the-buffer rule.
            let shown_elsewhere = self
                .panes
                .iter()
                .any(|p| p.buffer == name && p.id != self.selected_pane);
            if let Some(doc) = self.inactive_doc_mut(&name).filter(|_| shown_elsewhere) {
                let doc_id = doc.id;
                let end = doc.buffer.len();
                doc.buffer.replace(end..end, &text);
                let (new_end, line_count) = (doc.buffer.len(), doc.buffer.line_count());
                let line_h = f32::from(self.line_height).max(1.0);
                let content_h = line_count as f32 * line_h;
                for pane in self.panes.iter_mut().filter(|p| p.buffer == name) {
                    // Point at the tail so focusing the window lands on the latest
                    // output; scroll the (unfocused) pane to keep that tail in view
                    // as it streams, so the window doesn't look frozen.
                    pane.point = new_end;
                    if let Some((_, b)) = self.pane_bounds.iter().find(|(pid, _)| *pid == pane.id) {
                        pane.scroll = px((content_h - f32::from(b.size.height)).max(0.0));
                    }
                }
                self.multiplexer_host_on_text_edit(doc_id, end, end, "", &text);
                cx.notify();
                return;
            }
            if let Some(idx) = self.inactive_index(&name) {
                self.activate(idx, false, cx); // process output surfacing, not a user switch
            } else {
                self.switch_to_doc(make_document(name, None, ""));
            }
        }
        let end = self.active.buffer.len();
        self.active.buffer.replace(end..end, &text);
        let id = self.active.id;
        self.multiplexer_host_on_text_edit(id, end, end, "", &text);
        self.lines.clear();
        let new_end = self.active.buffer.len();
        self.move_to(new_end, cx);
        self.parse_full();
        cx.notify();
    }

    /// Re-fontify Org buffer `name` in place, whether or not it is active. The
    /// active path is the ordinary current-buffer fontify; for a buffer living in
    /// an inactive [`Document`] (e.g. agent-shell streaming a reply into a
    /// non-selected pane) we publish a snapshot *of that buffer* so `org--fontify`'s
    /// reads (`buffer-string`, `current-buffer`, `buffer-local-get`) see it, and
    /// point [`render_redirect`](Self::render_redirect) at it so the overlay/indent
    /// writes it emits land there too — then restore the active snapshot. This is
    /// the `run_hook_blocking` pattern (publish → `call_action` → apply), so it
    /// reuses the exact Org fontifier without disturbing focus or the active buffer.
    pub(in crate::editor) fn fontify_org_buffer(&mut self, name: String, cx: &mut Context<Self>) {
        if self.active.name == name {
            self.publish_point();
            self.run_org_fontify(cx);
            return;
        }
        let Some(idx) = self.inactive_index(&name) else {
            // Not shown anywhere (or unknown) → nothing on screen to refresh.
            return;
        };
        self.publish_inactive_snapshot(idx);
        self.render_redirect = Some(name);
        self.run_org_fontify(cx);
        self.render_redirect = None;
        // Restore the active-buffer snapshot for the next read bridge.
        self.publish_point();
    }

    /// Run `org--fontify` against the published snapshot and apply its
    /// overlays, reporting (rather than hanging on) a fontifier that errors
    /// or runs past [`SYNC_HOOK_TIMEOUT`].
    fn run_org_fontify(&mut self, cx: &mut Context<Self>) {
        let (commands, error) = self
            .script
            .call_action_within("org--fontify", SYNC_HOOK_TIMEOUT);
        for command in commands {
            self.apply_command(command, cx);
        }
        if let Some(error) = error {
            self.echo(format!("org--fontify: {error}"), cx);
        }
    }

    /// The [`Document`] named `name` — the active buffer or an inactive
    /// snapshot. The one lookup every "operate on buffer N by name" method
    /// resolves through, so the active-vs-inactive dispatch lives here.
    pub(in crate::editor) fn doc(&self, name: &str) -> Option<&Document> {
        if self.active.name == name {
            Some(&self.active)
        } else {
            self.inactive_doc(name)
        }
    }

    /// Mutable twin of [`Self::doc`]. NOTE: text edits made through the
    /// returned document bypass the active buffer's edit pipeline (undo, LSP
    /// did-change, marker adjustment, re-highlight) — callers that modify the
    /// ACTIVE buffer's *text* must use the `edit`-based paths instead; this is
    /// for decorations/overlays and for inactive-buffer surgery.
    pub(in crate::editor) fn doc_mut(&mut self, name: &str) -> Option<&mut Document> {
        if self.active.name == name {
            Some(&mut self.active)
        } else {
            self.inactive_doc_mut(name)
        }
    }

    /// Every open buffer's [`Document`], the active one first.
    pub(in crate::editor) fn docs(&self) -> impl Iterator<Item = &Document> {
        std::iter::once(&self.active).chain(&self.inactive)
    }

    /// Mutable twin of [`Self::docs`] (same caveat as [`Self::doc_mut`]).
    pub(in crate::editor) fn docs_mut(&mut self) -> impl Iterator<Item = &mut Document> {
        std::iter::once(&mut self.active).chain(&mut self.inactive)
    }

    /// Whether some open buffer (active or inactive) is named `name`.
    pub(in crate::editor) fn has_buffer(&self, name: &str) -> bool {
        self.doc(name).is_some()
    }

    /// The position of the inactive buffer `name` in `inactive`.
    pub(in crate::editor) fn inactive_index(&self, name: &str) -> Option<usize> {
        self.inactive.iter().position(|d| d.name == name)
    }

    /// The inactive [`Document`] named `name` (never the active buffer).
    pub(in crate::editor) fn inactive_doc(&self, name: &str) -> Option<&Document> {
        self.inactive.iter().find(|d| d.name == name)
    }

    /// Mutable twin of [`Self::inactive_doc`].
    pub(in crate::editor) fn inactive_doc_mut(&mut self, name: &str) -> Option<&mut Document> {
        self.inactive.iter_mut().find(|d| d.name == name)
    }

    /// Make `doc` the active buffer, moving the current one to the back of the
    /// inactive list. Only the swap: callers parse, run hooks, and notify.
    pub(in crate::editor) fn switch_to_doc(&mut self, doc: Document) {
        let new_id = doc.id;
        let current = self.snapshot_active();
        self.inactive.push(current);
        self.install_active(doc);
        self.multiplexer_host_on_buffer_added(new_id);
    }

    /// Borrow the rope buffer named `name` — the active buffer or any inactive
    /// pane buffer. Used by the cross-buffer ediff primitives.
    pub(in crate::editor) fn buffer_named(&self, name: &str) -> Option<&Buffer> {
        self.doc(name).map(|d| &d.buffer)
    }

    /// Diff buffers `a` and `b` and hand each non-equal hunk to Steel `callback`.
    pub(in crate::editor) fn diff_buffers(&self, a: &str, b: &str, callback: &str) {
        let records = match (self.buffer_named(a), self.buffer_named(b)) {
            (Some(abuf), Some(bbuf)) => {
                let (ta, tb) = (abuf.full_text(), bbuf.full_text());
                let diff = crate::diff::TextDiff::from_lines(&ta, &tb);
                diff.ops()
                    .iter()
                    .filter_map(|op| {
                        let (tag, ar, br) = op.as_tag_tuple();
                        let name = match tag {
                            crate::diff::DiffTag::Equal => return None,
                            crate::diff::DiffTag::Delete => "delete",
                            crate::diff::DiffTag::Insert => "insert",
                            crate::diff::DiffTag::Replace => "replace",
                        };
                        let (abs, abe) = line_span(abuf, ar.start, ar.end);
                        let (bbs, bbe) = line_span(bbuf, br.start, br.end);
                        // Hunk text, escaped so each hunk stays a single tab-
                        // delimited record for Scheme: newlines to U+001F, tabs
                        // (Go, Makefiles, TSV) to U+001E. The hunk's final line
                        // break is dropped, or it decoded to an extra empty line.
                        let escape = |t: String| {
                            t.strip_suffix('\n')
                                .unwrap_or(&t)
                                .replace('\n', "\u{1f}")
                                .replace('\t', "\u{1e}")
                        };
                        let atext = escape(abuf.slice_to_string(abs..abe));
                        let btext = escape(bbuf.slice_to_string(bbs..bbe));
                        Some(format!(
                            "{name}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                            ar.start, ar.end, br.start, br.end, abs, abe, bbs, bbe, atext, btext
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => String::new(),
        };
        self.script.dispatch_action(callback, Some(&records));
    }

    /// Replace lines [ds,de) of buffer `dst` with lines [ss,se) of buffer `src`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::editor) fn buffer_copy_lines(
        &mut self,
        src: &str,
        ss: usize,
        se: usize,
        dst: &str,
        ds: usize,
        de: usize,
        cx: &mut Context<Self>,
    ) {
        let text = match self.buffer_named(src) {
            Some(buf) => {
                let (s, e) = line_span(buf, ss, se);
                buf.slice_to_string(s..e)
            }
            None => return,
        };
        if self.active.name == dst {
            let (s, e) = line_span(&self.active.buffer, ds, de);
            self.replace_region(s, e, &text, cx);
        } else if let Some(doc) = self.inactive_doc_mut(dst) {
            if doc.read_only {
                self.echo("Buffer is read-only", cx);
                return;
            }
            let (uri, full, narrow) = {
                let (s, e) = line_span(&doc.buffer, ds, de);
                doc.buffer.replace(s..e, &text);
                doc.reset_undo(); // unrecorded edit: old records are stale
                doc.modified = true;
                if let Some(h) = doc.highlighter.as_mut() {
                    h.set_text(doc.buffer.rope());
                }
                let snap = |p: usize| doc.buffer.snap(p);
                doc.selected_range = snap(doc.selected_range.start)..snap(doc.selected_range.end);
                if let Some(n) = doc.narrow.take() {
                    let ns = snap(crate::editor::narrow::shift_bound(
                        n.start,
                        s,
                        e,
                        text.len(),
                        false,
                    ));
                    let ne = snap(crate::editor::narrow::shift_bound(
                        n.end,
                        s,
                        e,
                        text.len(),
                        true,
                    ))
                    .max(ns);
                    if ne > ns && (ns > 0 || ne < doc.buffer.len()) {
                        doc.narrow = Some(ns..ne);
                        let cs = doc.selected_range.start.clamp(ns, ne);
                        let ce = doc.selected_range.end.clamp(ns, ne).max(cs);
                        doc.selected_range = cs..ce;
                    }
                }
                (
                    document_uri(doc),
                    doc.buffer.full_text(),
                    doc.narrow.clone(),
                )
            };
            // Like `replace_inactive_text`: an open LSP document must see the
            // new text, or later positions/diagnostics are computed against
            // the stale copy.
            self.lsp_sync_document(&uri, &full);
            // Keep any pane viewing this buffer on a valid char boundary in bounds.
            if let Some(idx) = self.inactive_index(dst) {
                for p in &mut self.panes {
                    if p.buffer == dst {
                        let mut pt = self.inactive[idx].buffer.snap(p.point);
                        if let Some(n) = &narrow {
                            pt = pt.clamp(n.start, n.end);
                        }
                        p.point = pt;
                    }
                }
            }
            cx.notify();
        }
    }

    /// Paint `face` over lines [sline,eline) of buffer `name` (active or not).
    pub(in crate::editor) fn buffer_highlight_lines(
        &mut self,
        name: &str,
        sline: usize,
        eline: usize,
        face: String,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc_mut(name) else {
            return;
        };
        let (s, e) = line_span(&doc.buffer, sline, eline);
        if s < e {
            doc.overlays.faces.push((s..e, SharedString::from(face)));
            cx.notify();
        }
    }

    /// Drop all face overlays from buffer `name` (active or inactive).
    pub(in crate::editor) fn buffer_clear_highlights(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(doc) = self.doc_mut(name)
            && !doc.overlays.faces.is_empty()
        {
            doc.overlays.faces.clear();
            cx.notify();
        }
    }

    // --- yasnippet session ------------------------------------------------
}
