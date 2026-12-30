//! LSP response handlers, generic Scheme bridge, and jump-back stack.

use std::path::PathBuf;

use gpui::Context;
use serde_json::{Value, json};

use super::super::*;
use super::{XREF_MARKER_RING_CAP, basename};
use crate::lsp::ParamsKind;

impl Editor {
    // --- result handlers ----------------------------------------------------

    /// Go to a single location, or offer multiple in a Helm picker (with a
    /// source preview pane) — RET jumps to the chosen one.
    pub(in crate::editor) fn goto_locations(
        &mut self,
        what: &str,
        locations: Vec<lsp::Location>,
        cx: &mut Context<Self>,
    ) {
        match locations.len() {
            0 => self.echo(format!("No {what} found"), cx),
            1 => {
                let loc = &locations[0];
                self.goto_file_position(loc.uri.clone(), loc.start.line, loc.start.character, cx);
            }
            _ => self.helm_locations(what, locations, cx),
        }
    }

    /// Open a Helm picker over `locations` (parallel candidate rows
    /// `file:line:col: source`), jumping to the chosen one on RET. The preview
    /// pane shows the source around the selected location.
    fn helm_locations(
        &mut self,
        what: &str,
        locations: Vec<lsp::Location>,
        cx: &mut Context<Self>,
    ) {
        let mut file_cache: HashMap<String, Vec<String>> = HashMap::new();
        let mut candidates = Vec::new();
        for loc in &locations {
            let path = lsp::uri_to_path(&loc.uri);
            // A server-named path outside every running server's workspace is
            // listed but never read from disk: previews would hand a
            // malicious server's chosen files to the picker (and leak their
            // contents into the UI) before the user picks anything.
            let allowed = PathBuf::from(&path);
            let lines = file_cache.entry(path.clone()).or_insert_with(|| {
                if !self.server_path_allowed(&allowed) {
                    return Vec::new();
                }
                std::fs::read_to_string(&path)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .collect()
            });
            let short = basename(&path);
            let text = lines.get(loc.start.line).map_or("", |s| s.trim());
            candidates.push(format!(
                "{short}:{}:{}: {text}",
                loc.start.line + 1,
                loc.start.character + 1
            ));
        }
        let source = HelmSource {
            name: format!("{what} ({})", locations.len()),
            candidates,
            annotations: HashMap::new(),
            dynamic: None,
            raw: false,
            action: HelmAction::GotoLocation(locations),
            preview: None,
            tab_group_id: None,
        };
        self.helm_open(format!("{what}: "), vec![source], String::new(), cx);
    }

    /// The source-context preview for an LSP location: a windowed slice of the
    /// file with the target line marked, shown in the Helm preview pane.
    pub(in crate::editor) fn location_preview(&self, loc: &lsp::Location) -> String {
        let path = lsp::uri_to_path(&loc.uri);
        // Same boundary as the picker: no disk read for server-named paths
        // outside the workspace roots (or open buffers).
        if !self.server_path_allowed(&PathBuf::from(&path)) {
            return String::new();
        }
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = content.lines().collect();
        let target = loc.start.line;
        const CONTEXT: usize = 8;
        let start = target.saturating_sub(CONTEXT);
        let end = (target + CONTEXT + 1).min(lines.len());
        let short = basename(&path);
        let mut out = vec![format!("{short}:{}", target + 1), String::new()];
        for (i, line) in lines.iter().enumerate().take(end).skip(start) {
            let marker = if i == target { ">" } else { " " };
            out.push(format!("{marker} {:>4}  {line}", i + 1));
        }
        out.join("\n")
    }

    /// Open `uri` (or stay if it's the active buffer) and move point to the LSP
    /// position. Cross-file jumps read the file synchronously (source files are
    /// small) so point can land precisely once the buffer is installed.
    pub(in crate::editor) fn goto_file_position(
        &mut self,
        uri: String,
        line: usize,
        character: usize,
        cx: &mut Context<Self>,
    ) {
        // Remember where we are so `xref-pop-marker` can return here.
        self.xref_push_marker();
        let path = PathBuf::from(lsp::uri_to_path(&uri));
        let same = self.active.path.as_deref() == Some(path.as_path());
        if !same {
            // A server-chosen path outside every running server's workspace
            // (and not an open buffer) is never opened: visiting it would
            // read the file and `didOpen` its full text back to the server
            // that named it.
            if !self.server_path_allowed(&path) {
                self.echo(
                    format!(
                        "Refusing to open {}: outside the language server's workspace",
                        path.display()
                    ),
                    cx,
                );
                return;
            }
            if !self.visit_path(&path, || uri.clone(), cx) {
                return; // unreadable target — stay put (the error was echoed)
            }
        }
        let offset = self.active.buffer.position_to_byte(line, character);
        self.move_to(offset, cx);
    }

    /// Make `path` the active buffer when it isn't already: prefer an already-open
    /// inactive buffer (just activate it), otherwise read the file from disk and
    /// open it. `fallback_name` supplies the buffer name when `path` has no file
    /// component. The caller is responsible for the "is it already active?" check
    /// and for positioning point afterward. Returns whether the buffer was
    /// switched — an unreadable file (permissions, non-UTF-8, …) is reported and
    /// leaves the editor unchanged, so a later save can't truncate it.
    fn visit_path(
        &mut self,
        path: &Path,
        fallback_name: impl FnOnce() -> String,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(index) = self
            .inactive
            .iter()
            .position(|d| d.path.as_deref() == Some(path))
        {
            self.activate(index, true, cx);
            return true;
        }
        let stamp = crate::save::stamp(path);
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            // Missing file → visit it as a fresh (empty) buffer, matching
            // `find_file`'s new-file flow.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                self.echo(format!("Could not open {}: {err}", path.display()), cx);
                return false;
            }
        };
        let name = path
            .file_name()
            .map_or_else(fallback_name, |f| f.to_string_lossy().into_owned());
        if !self.is_visiting(&super::buffers::file_identity(path)) {
            crate::save::note_synced(path, stamp, contents.as_bytes());
        }
        self.open_file(name, path.to_path_buf(), contents, cx);
        true
    }

    // --- generic Scheme bridge + jump-back stack ----------------------------

    /// Push the current location onto the jump-back ring (`pop-tag-mark`).
    pub(in crate::editor) fn xref_push_marker(&mut self) {
        self.xref_marker_stack
            .push((self.active.path.clone(), self.point()));
        // Bound the ring so it can't grow without limit.
        if self.xref_marker_stack.len() > XREF_MARKER_RING_CAP {
            self.xref_marker_stack.remove(0);
        }
    }

    /// Pop the jump-back ring and return there (Emacs `pop-tag-mark`, vim C-o).
    pub(in crate::editor) fn xref_pop_marker(&mut self, cx: &mut Context<Self>) {
        let Some((path, offset)) = self.xref_marker_stack.pop() else {
            self.echo("No further jump-back markers", cx);
            return;
        };
        if let Some(path) = path
            && self.active.path.as_deref() != Some(path.as_path())
            && !self.visit_path(&path, String::default, cx)
        {
            return; // unreadable target — stay put (the error was echoed)
        }
        let offset = offset.min(self.active.buffer.len());
        self.move_to(offset, cx);
    }

    /// The active buffer's LSP language id + URI, or `None` (with an echo) when
    /// there's no server-eligible buffer.
    pub(in crate::editor) fn lsp_language_uri(&self) -> Option<(String, String)> {
        Some((self.active_language()?, self.active_uri()))
    }

    /// Base request params for `kind`, with the active buffer's URI/position/
    /// range filled in. `extra` (a JSON object) is merged over the base; for
    /// [`ParamsKind::Raw`] the base is empty and `extra` is used verbatim.
    pub(in crate::editor) fn lsp_build_params(
        &self,
        kind: ParamsKind,
        extra: Value,
        uri: &str,
        tab_size: usize,
    ) -> Value {
        let buffer = &self.active.buffer;
        let range_json = |start: usize, end: usize| {
            let (sl, sc) = buffer.byte_to_position(start);
            let (el, ec) = buffer.byte_to_position(end);
            json!({ "start": { "line": sl, "character": sc }, "end": { "line": el, "character": ec } })
        };
        let position = || {
            let (line, character) = buffer.byte_to_position(self.point());
            json!({ "line": line, "character": character })
        };
        let mut params = match kind {
            ParamsKind::Document => json!({ "textDocument": { "uri": uri } }),
            ParamsKind::Range => json!({
                "textDocument": { "uri": uri },
                "range": range_json(0, buffer.len())
            }),
            ParamsKind::Region => {
                let region = if self.active.mark_active {
                    self.active.selected_range.clone()
                } else {
                    buffer.line_range_at(self.point())
                };
                json!({
                    "textDocument": { "uri": uri },
                    "range": range_json(region.start, region.end),
                    "options": { "tabSize": tab_size, "insertSpaces": true }
                })
            }
            ParamsKind::Positions => {
                json!({ "textDocument": { "uri": uri }, "positions": [position()] })
            }
            ParamsKind::Raw => json!({}),
            ParamsKind::Position => {
                json!({ "textDocument": { "uri": uri }, "position": position() })
            }
        };
        match (params.as_object_mut(), extra) {
            (Some(base), Value::Object(ext)) => base.extend(ext),
            (_, extra) if kind == ParamsKind::Raw => params = extra,
            _ => {}
        }
        params
    }

    /// The generic `(lsp-request method kind params callback)` bridge: send any
    /// request and deliver its result JSON to the Steel `callback`.
    pub(in crate::editor) fn lsp_script_request(
        &mut self,
        method: String,
        kind: ParamsKind,
        params_json: String,
        callback: String,
        cx: &mut Context<Self>,
    ) {
        let Some((_, uri)) = self.lsp_language_uri() else {
            self.echo(NO_LSP_FOR_BUFFER, cx);
            return;
        };
        let extra: Value = serde_json::from_str(&params_json).unwrap_or(Value::Null);
        let tab_size = cx.global::<crate::settings::Settings>().tab_width();
        let params = self.lsp_build_params(kind, extra, &uri, tab_size);
        if !self.lsp_dispatch(&method, params, PendingRequest::Script(callback)) {
            self.echo(NO_LSP_FOR_BUFFER, cx);
        }
    }

    /// `(lsp-apply-workspace-edit json)`: apply a `WorkspaceEdit` (from a Scheme
    /// handler) across files.
    pub(in crate::editor) fn lsp_apply_workspace_edit_json(
        &mut self,
        json_text: String,
        cx: &mut Context<Self>,
    ) {
        let value: Value = serde_json::from_str(&json_text).unwrap_or(Value::Null);
        let edit = lsp::parse_workspace_edit(&value);
        self.apply_workspace_edit(edit, cx);
    }

    /// `(lsp-apply-text-edits json)`: apply `TextEdit[]` to the active buffer.
    pub(in crate::editor) fn lsp_apply_text_edits_json(
        &mut self,
        json_text: String,
        cx: &mut Context<Self>,
    ) {
        let value: Value = serde_json::from_str(&json_text).unwrap_or(Value::Null);
        let edits = lsp::parse_text_edits(&value);
        self.apply_format_edits(edits, cx);
    }

    /// Render document/workspace symbols into `*lsp-symbols*` (RET visits).
    pub(in crate::editor) fn show_symbols(
        &mut self,
        symbols: Vec<lsp::SymbolInfo>,
        cx: &mut Context<Self>,
    ) {
        if symbols.is_empty() {
            self.echo("No symbols", cx);
            return;
        }
        let mut rows = Vec::new();
        let mut targets = Vec::new();
        for sym in &symbols {
            let indent = "  ".repeat(sym.depth);
            let kind = lsp::symbol_kind_name(sym.kind);
            let container = if sym.container.is_empty() {
                String::new()
            } else {
                format!("  ({})", sym.container)
            };
            rows.push(format!("{indent}{kind}  {}{container}", sym.name));
            targets.push((sym.uri.clone(), sym.start.line, sym.start.character));
        }
        self.xref_targets = targets;
        let text = format!("Symbols ({})\n\n{}", symbols.len(), rows.join("\n"));
        self.render_buffer(
            "*lsp-symbols*".into(),
            "lsp-xref-mode".into(),
            text,
            Vec::new(),
            cx,
        );
    }

    /// RET in an `*lsp-xref*` / `*lsp-symbols*` buffer: visit row N's target.
    /// The first two rows are the header + blank line, so row 0 maps to target 0.
    pub(in crate::editor) fn lsp_xref_visit(&mut self, cx: &mut Context<Self>) {
        let row = self.active.buffer.line_index_at_byte(self.point());
        let Some(index) = row.checked_sub(2) else {
            return; // header / blank line
        };
        if let Some((uri, line, character)) = self.xref_targets.get(index).cloned() {
            self.goto_file_position(uri, line, character, cx);
        }
    }

    /// Show hover documentation in the echo area (minibuffer), Emacs eldoc-style.
    /// Multi-line docs are collapsed to a single line: markdown code fences and
    /// blank lines are dropped and the rest joined, so the signature and summary
    /// stay readable on one line.
    pub(in crate::editor) fn show_hover(&mut self, text: String, cx: &mut Context<Self>) {
        let line = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("```"))
            .collect::<Vec<_>>()
            .join("  ");
        if line.is_empty() {
            self.echo("No documentation at point", cx);
        } else {
            self.echo(line, cx);
        }
    }

    /// `(lsp-apply-text-edits json)`'s worker: apply `edits` to the active
    /// buffer (whole-buffer replace, one undo step), keeping point clamped.
    pub(in crate::editor) fn apply_format_edits(
        &mut self,
        edits: Vec<lsp::TextEdit>,
        cx: &mut Context<Self>,
    ) {
        self.apply_format_edits_active(&edits, false, cx);
    }

    fn apply_format_edits_active(
        &mut self,
        edits: &[lsp::TextEdit],
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.active.buffer.full_text();
        let formatted = lsp::apply_edits_to_text(&current, edits);
        if edits.is_empty() || formatted == current {
            if !quiet {
                self.echo("No formatting changes", cx);
            }
        } else {
            let point = self.point();
            self.replace_whole_buffer(&formatted, point, cx);
            if !quiet {
                self.echo("Formatted buffer", cx);
            }
        }
    }

    /// A `textDocument/formatting` response: apply it to the document it was
    /// requested for — active or not — unless that document changed since
    /// (the edits' positions would be stale) or was killed. For format-on-save
    /// (`save` = its token) the formatted document is then written, unless
    /// the timeout already saved it unformatted.
    pub(super) fn apply_format_response(
        &mut self,
        edits: Vec<lsp::TextEdit>,
        target: &RequestTarget,
        save: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(token) = save
            && self.formatting_for_save.get(&target.uri) != Some(&token)
        {
            return; // timed out (saved unformatted) or the buffer was killed
        }
        match self.target_tick(target) {
            Some(tick) if tick == target.tick => match self.document_for_uri(&target.uri) {
                Some(None) => self.apply_format_edits_active(&edits, save.is_some(), cx),
                Some(Some(idx)) => {
                    let current = self.inactive[idx].buffer.full_text();
                    let formatted = lsp::apply_edits_to_text(&current, &edits);
                    if formatted != current {
                        self.replace_inactive_text(idx, &formatted, true);
                    }
                }
                None => {}
            },
            Some(_) if save.is_some() => {
                self.echo("Buffer changed while formatting; saving unformatted", cx)
            }
            Some(_) => self.echo("Buffer changed while formatting; edits discarded", cx),
            None => {}
        }
        if let Some(token) = save {
            self.finish_format_on_save(&target.uri, token, cx);
        }
    }

    /// Apply a workspace edit (rename / code action / `workspace/applyEdit`):
    /// the active buffer in place (undoable), other files on disk (and
    /// refreshed if open). Returns the per-file failures (empty = all applied).
    pub(in crate::editor) fn apply_workspace_edit(
        &mut self,
        edit: lsp::WorkspaceEdit,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        if edit.changes.is_empty() {
            self.echo("Nothing to change", cx);
            return Vec::new();
        }
        let mut files = 0;
        let mut total = 0;
        // Files whose disk write (or read) failed — reported in the echo so a
        // partially-applied rename is never silently presented as a success.
        let mut failed: Vec<String> = Vec::new();
        for (uri, edits) in &edit.changes {
            let path = PathBuf::from(lsp::uri_to_path(uri));
            total += edits.len();
            // Match open buffers by canonical identity (as `find_file` does): a
            // buffer opened via a symlink / relative path / `/tmp` alias must be
            // edited in place, not bypassed by a disk write it would then clobber.
            let identity = super::buffers::file_identity(&path);
            let visits = |d: &Document| super::buffers::visits_identity(d, &identity);
            if visits(&self.active) {
                // Active buffer: edit in place so it's undoable + reparsed.
                let current = self.active.buffer.full_text();
                let updated = lsp::apply_edits_to_text(&current, edits);
                if updated != current {
                    let point = self.point();
                    self.replace_whole_buffer(&updated, point, cx);
                }
            } else if let Some(idx) = self.inactive.iter().position(visits) {
                // Open but not active: rewrite its buffer (undoably, and synced
                // to its servers — they'd otherwise keep the pre-edit text) and
                // persist to disk.
                let current = self.inactive[idx].buffer.full_text();
                let updated = lsp::apply_edits_to_text(&current, edits);
                if updated != current {
                    self.replace_inactive_text(idx, &updated, true);
                }
                // Write/re-watch via the buffer's own spelling of the path — the
                // file watch is keyed by it.
                let path = self.inactive[idx].path.clone().unwrap_or(path);
                match crate::save::write_now(&path, updated.as_bytes()) {
                    // Only a successful write makes the buffer clean; on failure
                    // it keeps its (edited) unsaved state so nothing is lost.
                    Ok(()) => {
                        self.inactive[idx].modified = false;
                        let doc_uri = document_uri(&self.inactive[idx]);
                        self.lsp_did_save(&doc_uri);
                        self.rewatch_file(&path, cx);
                    }
                    Err(err) => {
                        self.inactive[idx].modified = true;
                        failed.push(format!("{}: {err}", path.display()));
                    }
                }
            } else {
                // Not open: apply on disk. An unreadable existing file must NOT
                // be treated as empty — the edits would then overwrite it.
                let current = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(err) => {
                        failed.push(format!("{}: {err}", path.display()));
                        continue;
                    }
                };
                let updated = lsp::apply_edits_to_text(&current, edits);
                if let Err(err) = crate::save::write_now(&path, updated.as_bytes()) {
                    failed.push(format!("{}: {err}", path.display()));
                    continue;
                }
            }
            files += 1;
        }
        let mut message = format!("Applied {total} edit(s) across {files} file(s)");
        if !failed.is_empty() {
            message.push_str(&format!(
                "; {} file(s) failed: {}",
                failed.len(),
                failed.join("; ")
            ));
        }
        self.echo(message, cx);
        failed
    }

    /// List code actions in `*lsp-actions*` (RET applies). Edit-only actions
    /// apply immediately; command actions run via `workspace/executeCommand`.
    pub(in crate::editor) fn show_code_actions(
        &mut self,
        actions: Vec<lsp::CodeAction>,
        cx: &mut Context<Self>,
    ) {
        if actions.is_empty() {
            self.echo("No code actions available", cx);
            return;
        }
        let candidates: Vec<String> = actions
            .iter()
            .enumerate()
            .map(|(i, a)| format!("{}. {}", i + 1, a.title))
            .collect();
        // Kept in sync for the buffer-based RET path (`lsp-apply-code-action`),
        // which some keymaps may still reach.
        self.code_actions = actions.clone();
        self.code_actions_source = Some(self.active.name.clone());
        let source = HelmSource {
            name: format!("Code actions ({})", actions.len()),
            candidates,
            annotations: HashMap::new(),
            dynamic: None,
            raw: false,
            action: HelmAction::ApplyCodeAction(actions),
            preview: None,
            tab_group_id: None,
        };
        self.helm_open("Code action: ".into(), vec![source], String::new(), cx);
    }

    /// A preview of what a code action will do: its title plus a per-file summary
    /// of the edits (and any server command), shown in the Helm preview pane.
    pub(in crate::editor) fn code_action_preview(action: &lsp::CodeAction) -> String {
        let mut out = vec![action.title.clone(), String::new()];
        match &action.edit {
            Some(edit) if !edit.changes.is_empty() => {
                for (uri, edits) in &edit.changes {
                    let path = lsp::uri_to_path(uri);
                    let short = basename(&path);
                    out.push(format!("{short} — {} edit(s)", edits.len()));
                    for e in edits {
                        let new = e.new_text.replace('\n', "\\n");
                        let new = if new.chars().count() > 60 {
                            format!("{}…", new.chars().take(60).collect::<String>())
                        } else {
                            new
                        };
                        out.push(format!("  {}: {new}", e.start.line + 1));
                    }
                }
            }
            _ => {}
        }
        if let Some((command, _)) = &action.command {
            out.push(format!("Command: {command}"));
        }
        if out.len() == 2 {
            out.push("(no preview available)".to_string());
        }
        out.join("\n")
    }

    /// RET in `*lsp-actions*`: apply the action on the current row.
    pub(in crate::editor) fn lsp_apply_code_action(&mut self, cx: &mut Context<Self>) {
        let row = self.active.buffer.line_index_at_byte(self.point());
        let Some(index) = row.checked_sub(2) else {
            return;
        };
        let Some(action) = self.code_actions.get(index).cloned() else {
            return;
        };
        // Return to the source buffer before applying, so edits land there (the
        // `*lsp-actions*` buffer is active when this runs): the one the actions
        // were requested in, else the most recently used file buffer.
        let source = self.code_actions_source.clone();
        if source.as_deref() != Some(self.active.name.as_str()) {
            let idx = source
                .and_then(|name| self.inactive.iter().position(|d| d.name == name))
                .or_else(|| self.inactive.iter().rposition(|d| d.special.is_none()));
            if let Some(idx) = idx {
                self.activate(idx, true, cx);
            }
        }
        self.apply_code_action(action, cx);
    }

    /// Apply a resolved code action to the current buffer: its workspace edit
    /// and/or the server `command`. The caller must have the source buffer
    /// active.
    pub(in crate::editor) fn apply_code_action(
        &mut self,
        action: lsp::CodeAction,
        cx: &mut Context<Self>,
    ) {
        // A literal without its edit may be lazily filled in: when the server
        // supports it, resolve first (the response re-enters here with
        // `resolve` cleared); otherwise apply it as it stands.
        let can_resolve = self
            .active_language()
            .and_then(|l| self.servers.get(&l))
            .is_some_and(|s| s.caps.code_action_resolve);
        if can_resolve && let Some(raw) = action.resolve.clone() {
            let mut original = action.clone();
            original.resolve = None;
            let kind = PendingRequest::ResolveCodeAction(Box::new(original));
            if self.lsp_dispatch("codeAction/resolve", raw, kind) {
                return;
            }
        }
        let had_edit = action.edit.is_some();
        if let Some(edit) = action.edit {
            // A code action comes from the server: its edit targets are bound
            // by the same workspace boundary as applyEdit/rename.
            self.apply_server_workspace_edit(edit, cx);
        }
        if let Some((command, arguments)) = action.command {
            self.lsp_execute_command(command, arguments, cx);
        } else if !had_edit {
            self.echo("Code action had no edit", cx);
        }
    }

    /// Send `workspace/executeCommand` (a code action's server command). No
    /// response is tracked; the server applies its effect via diagnostics/edits.
    pub(in crate::editor) fn lsp_execute_command(
        &mut self,
        command: String,
        arguments: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(language) = self.active_language() else {
            return;
        };
        let params = json!({ "command": command, "arguments": arguments });
        if let Some(server) = self.servers.get_mut(&language)
            && server.ready
        {
            server.client.request("workspace/executeCommand", params);
            self.echo("Ran code action", cx);
        }
    }
}
