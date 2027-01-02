//! LSP server lifecycle, document synchronization, completion popup, and polling for [`Editor`].

use gpui::Context;

use crate::lsp::{self, CompletionItem};

use super::super::*;

impl Editor {
    // --- LSP --------------------------------------------------------------

    /// The URI identifying the active buffer for LSP (see [`document_uri`]).
    /// Whether the active buffer visits a file on another host (`/ssh:…`):
    /// local-only machinery (language servers, the git gutter, file watches)
    /// leaves it alone.
    pub(in crate::editor) fn active_is_remote(&self) -> bool {
        self.active
            .path
            .as_deref()
            .is_some_and(crate::remote::is_remote)
    }

    pub(in crate::editor) fn active_uri(&self) -> String {
        document_uri(&self.active)
    }

    /// The LSP language id for the active buffer: the Scheme-configured mapping
    /// for its file extension, or — when there's no file — the active mode's
    /// language (so `*scratch*` in steel-mode resolves to `scheme`).
    pub(in crate::editor) fn active_language(&self) -> Option<String> {
        // An explicitly-entered `macros-steel` mode (`M-x macros-steel-mode`) forces
        // the editor-aware `macros-scheme` server even for a plain `.scm` file whose
        // path wouldn't otherwise match — the escape hatch's whole purpose. Without
        // this the extension map below would resolve `.scm` to `scheme` and the
        // mode's declared language would be silently ignored.
        if self.active.modes.active_language() == Some("macros-scheme") {
            return Some("macros-scheme".to_string());
        }
        if let Some(language) = self
            .active
            .path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .and_then(|ext| self.extensions.get(ext))
        {
            // Editor config / extension Scheme uses a distinct `macros-scheme`
            // server (seeded with the editor API); plain `.scm` stays on the
            // vanilla `scheme` server. The split is by path, so it can't live in
            // the extension map — apply it here.
            if language == "scheme"
                && self
                    .active
                    .path
                    .as_deref()
                    .is_some_and(crate::runtime::is_macros_scheme_path)
            {
                return Some("macros-scheme".to_string());
            }
            return Some(language.clone());
        }
        self.active.modes.active_language().map(str::to_string)
    }

    /// The wire `languageId` for the active buffer's `didOpen`. Resolved from the
    /// file extension via the `language_ids` map (`set-language-id`), falling
    /// back to the server key (`active_language`) when no override is set. This
    /// is what lets a `.tsx` file open as `typescriptreact` on the shared
    /// `typescript` server, so JSX isn't flagged as syntax errors.
    pub(in crate::editor) fn active_language_id(&self, server_key: &str) -> String {
        self.active
            .path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .and_then(|ext| self.language_ids.get(ext))
            .cloned()
            .unwrap_or_else(|| server_key.to_string())
    }

    /// Run the active buffer's mode hooks once (Emacs `run-mode-hooks`). For
    /// each mode in the MAJOR CHAIN, every Scheme function registered with
    /// `add-hook` on the mode's name, `<mode>-hook` or `<mode>-mode-hook` is
    /// called (deduplicated, so a function on both `fundamental` and `steel`
    /// runs once). Minor modes' hooks fire on their own enable/disable, not
    /// here — otherwise they'd re-fire on every major-mode switch. This is
    /// where steel-mode's `(add-hook "steel" "enable-lsp")` brings up the
    /// LSP — entirely Scheme-driven, with the default set in `steel-mode.scm`.
    pub fn run_mode_hooks_once(&mut self, cx: &mut Context<Self>) {
        if !self.active.hooks_ran {
            self.active.hooks_ran = true;
            let names = self.active.modes.major_chain_names();
            self.fire_mode_hooks(&names);
        }
        // Every activation path ends here, so globalized minor modes run
        // TURN-ON in a buffer the first time it is seen while they're on.
        self.run_globalized_turn_ons();
        let _ = cx;
    }

    /// Fire the hooks registered for `modes` — each mode's `<mode>`,
    /// `<mode>-hook` and `<mode>-mode-hook` keys — deduplicated ACROSS modes
    /// (a function on both `fundamental` and `steel` runs once).
    /// `run_mode_hooks_once` walks the stack's major chain with this;
    /// minor-mode enable/disable fire their own mode's hooks through it too.
    /// The minor modes on in the active buffer: its own stack entries plus
    /// the editor-wide `:global` ones (what `minor-mode-active?` and
    /// `describe-mode` see).
    pub(in crate::editor) fn active_minor_names(&self) -> Vec<&str> {
        let mut names = self.active.modes.minor_names();
        for g in self.keymap.global_minors() {
            if !names.contains(&g.as_str()) {
                names.push(g);
            }
        }
        names
    }

    /// Mode-line lighters of the `:global` minor modes that are on (the name
    /// when the mode has no lighter).
    pub(in crate::editor) fn global_minor_lighters(&self) -> Vec<String> {
        self.keymap
            .global_minors()
            .iter()
            .map(|g| {
                self.mode_registry
                    .get(g)
                    .and_then(|d| d.lighter.clone())
                    .unwrap_or_else(|| g.clone())
            })
            .collect()
    }

    /// Switch a minor mode on/off: a `:global` one in the keymap's global
    /// layer (hooks fire ONCE per toggle, not per buffer), a buffer-local one
    /// on the active buffer's stack. Idempotent: hooks fire only on a real
    /// transition.
    pub(in crate::editor) fn set_minor_mode(&mut self, name: &str, on: bool) {
        let global = self.mode_registry.get(name).is_some_and(|d| d.global);
        if global {
            if !self.keymap.set_global_minor(name, on) {
                return;
            }
            self.fire_mode_hooks(&[name.to_string()]);
            if on {
                self.run_globalized_turn_ons();
            } else {
                self.globalized_off(name);
            }
            return;
        }
        if on == self.active.modes.minor(name) {
            // A no-op explicit disable still counts as "applied": the user
            // turned the mode off before this buffer ever applied its init,
            // and that decision must survive the first init push.
            if !on {
                self.active.init_minors_done.insert(name.to_string());
            }
            return;
        }
        // Any explicit toggle counts as this buffer having decided the mode's
        // init state: `push_init_minors` (first activation, and re-runs for
        // late-registered modes) must not re-decide over it, or the disable
        // resurrects on the next buffer switch.
        self.active.init_minors_done.insert(name.to_string());
        if on {
            let lighter = self.mode_registry.get(name).and_then(|d| d.lighter.clone());
            self.active.modes.push(Mode {
                name: name.to_string(),
                language: None,
                minor: true,
                lighter,
            });
        } else {
            self.active.modes.remove_minor(name);
        }
        self.fire_mode_hooks(&[name.to_string()]);
    }

    /// Run the TURN-ON function of every globalized minor mode that is on in
    /// the active buffer — only where it hasn't run since the global mode was
    /// enabled (a major-mode switch clears the buffer's marks, so TURN-ON
    /// re-decides by major mode, Emacs parity).
    pub(in crate::editor) fn run_globalized_turn_ons(&mut self) {
        let due: Vec<GlobalizedMinor> = self
            .globalized_minors
            .iter()
            .filter(|g| self.keymap.global_minor(&g.global))
            .filter(|g| !self.active.globalized_ran.contains(&g.global))
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        self.publish_point();
        for g in due {
            self.active.globalized_ran.push(g.global.clone());
            self.script.dispatch_action(&g.turn_on, None);
        }
    }

    /// A globalized minor mode was switched off: turn its buffer-local MODE
    /// off in EVERY buffer and forget where TURN-ON ran, so a later enable
    /// re-runs it everywhere. MODE's hooks fire once (in the active buffer),
    /// if it was on anywhere.
    pub(in crate::editor) fn globalized_off(&mut self, global: &str) {
        let modes: Vec<String> = self
            .globalized_minors
            .iter()
            .filter(|g| g.global == global)
            .map(|g| g.mode.clone())
            .collect();
        let mut fired = Vec::new();
        for doc in std::iter::once(&mut self.active).chain(self.inactive.iter_mut()) {
            doc.globalized_ran.retain(|g| g != global);
            for mode in &modes {
                if doc.modes.minor(mode) {
                    doc.modes.remove_minor(mode);
                    if !fired.contains(mode) {
                        fired.push(mode.clone());
                    }
                }
            }
        }
        if !fired.is_empty() {
            self.fire_mode_hooks(&fired);
        }
    }

    pub(in crate::editor) fn fire_mode_hooks(&mut self, modes: &[String]) {
        let mut seen = std::collections::HashSet::new();
        let mut to_run = Vec::new();
        for mode in modes {
            // `(add-hook "grid-mode" f)`, Emacs's `(add-hook "grid-mode-hook"
            // f)` and — for the bare-named bundled modes — `(add-hook
            // "rust-mode-hook" f)` all run.
            let emacs_name = format!("{mode}-hook");
            let command_name = format!("{mode}-mode-hook");
            for key in [mode.as_str(), emacs_name.as_str(), command_name.as_str()] {
                if let Some(functions) = self.hooks.get(key) {
                    for function in functions {
                        if seen.insert(function.clone()) {
                            to_run.push(function.clone());
                        }
                    }
                }
            }
        }
        if to_run.is_empty() {
            return;
        }
        // Hooks run after the mode change applied: republish so they read
        // the new stack (`major-mode`, `minor-mode-enabled?`), not the
        // snapshot from before the command that changed it.
        self.publish_point();
        for function in to_run {
            // Dispatch to the engine thread; results apply via the drain task.
            self.script.dispatch_action(&function, None);
        }
    }

    /// Diagnostics for the active buffer, mapped to byte offsets.
    pub fn active_diagnostics(&self) -> Vec<Diagnostic> {
        let uri = self.active_uri();
        let Some(raw) = self.diagnostics.get(&uri) else {
            return Vec::new();
        };
        raw.iter()
            .map(|d| {
                let start = self
                    .active
                    .buffer
                    .position_to_byte(d.start.line, d.start.character);
                let end = self
                    .active
                    .buffer
                    .position_to_byte(d.end.line, d.end.character)
                    .max(start);
                Diagnostic {
                    range: start..end,
                    severity: d.severity,
                    message: d.message.clone(),
                }
            })
            .collect()
    }

    /// `(errors, warnings)` counts for the active buffer, or `None` when there
    /// are no diagnostics at all.
    pub fn diagnostic_counts(&self) -> Option<(usize, usize)> {
        let raw = self.diagnostics.get(&self.active_uri())?;
        if raw.is_empty() {
            return None;
        }
        let errors = raw
            .iter()
            .filter(|d| d.severity == lsp::Severity::Error)
            .count();
        let warnings = raw
            .iter()
            .filter(|d| d.severity == lsp::Severity::Warning)
            .count();
        Some((errors, warnings))
    }

    /// `E:n W:n` summary for the mode line, or `None` if clean.
    pub fn diagnostic_summary(&self) -> Option<String> {
        let (errors, warnings) = self.diagnostic_counts()?;
        Some(format!("E:{errors} W:{warnings}"))
    }

    /// The diagnostic message at point, if any (shown in the echo area). Collapsed
    /// to a single line — the echo row shapes it with `shape_line`, which panics
    /// on a newline, and LSP diagnostics (e.g. ocamllsp type errors) are often
    /// multi-line.
    pub(in crate::editor) fn diagnostic_at_offset(&self, offset: usize) -> Option<String> {
        self.active_diagnostics()
            .into_iter()
            .find(|d| d.range.contains(&offset) || d.range.start == offset)
            .map(|d| crate::util::single_line(&d.message))
    }

    pub(in crate::editor) fn diagnostic_at_point(&self) -> Option<String> {
        self.diagnostic_at_offset(self.point())
    }

    /// `completion-at-point`: try the Scheme CAPFs first (on the engine thread,
    /// results arrive via `apply_capf_result`); if none are registered, go
    /// straight to LSP.
    pub(in crate::editor) fn completion_at_point(&mut self, cx: &mut Context<Self>) {
        // The ANVIL REPL completes against its *live image* (its actual
        // bindings, including everything you've defined this session), not the
        // main engine's CAPFs or LSP — SLIME-style symbol completion. Uses a
        // Lisp-symbol boundary so `string->number` completes as one token.
        if self.active.modes.names().last().copied() == Some("anvil-repl-mode") {
            let point = self.point();
            let start = self.active.buffer.backward_symbol(point);
            let prefix = self.active.buffer.slice_to_string(start..point);
            self.stamp_completion_request();
            self.anvil.complete(&prefix, start, point);
            return;
        }
        let capf_enabled = cx.global::<crate::settings::Settings>().completion_capf();
        if capf_enabled && !self.capf_functions.is_empty() {
            let point = self.point();
            let start = self.active.buffer.word_start(point);
            let prefix = self.active.buffer.slice_to_string(start..point);
            self.publish_point();
            self.stamp_completion_request();
            self.script
                .dispatch_capf(self.capf_functions.clone(), &prefix, start, point);
            return;
        }
        self.completion_at_point_lsp(cx);
    }

    /// Where the completion prefix ending at `point` starts. Lisp buffers use a
    /// symbol boundary, so `plot-b` or `string->` is one token — what Scheme
    /// servers (the builtin one included) match labels against; a word-only
    /// prefix (`b`) would filter every returned `plot-…` label out. Elsewhere
    /// it's `word_start`, not `backward_word`: right after `self.` the prefix
    /// must be empty, or a motion-style word jump would filter every member
    /// candidate out.
    pub(in crate::editor) fn completion_prefix_start(&self, point: usize) -> usize {
        if self.is_lisp_buffer() {
            self.active.buffer.backward_symbol(point)
        } else {
            self.active.buffer.word_start(point)
        }
    }

    /// Request completions from the active buffer's language server.
    pub(in crate::editor) fn completion_at_point_lsp(&mut self, cx: &mut Context<Self>) {
        // A full-sync server (the builtin Steel one) gets edits debounced: send
        // the pending text first, or it completes against the line as it was
        // before the last keystrokes (wrong prefix, wrong scope).
        self.flush_lsp_fullsync();
        let Some(language) = self.active_language() else {
            // Same contract as the !sent path below: drop the auto flag (or it
            // jams auto-completion for the session) and only echo for explicit
            // requests.
            if !std::mem::take(&mut self.completion_auto_pending) {
                self.echo(NO_LSP_FOR_BUFFER, cx);
            }
            return;
        };
        let uri = self.active_uri();
        let point = self.point();
        let (line, character) = self.active.buffer.byte_to_position(point);
        // The range becomes the popup anchor AND the live filter prefix, so it
        // must match what the server treats as the prefix — see
        // `completion_prefix_start`.
        let word_range = self.completion_prefix_start(point)..point;
        let sent = if let Some(server) = self.servers.get_mut(&language) {
            if server.ready && server.open.contains(&uri) {
                // A newer request supersedes the in-flight one: its response
                // would be dropped anyway, so let the server stop working on it.
                if let Some(old) = server.pending_completion.take() {
                    server.client.cancel(old.id);
                }
                let id = server.client.completion(&uri, line, character);
                server.pending_completion = Some(PendingCompletion {
                    id,
                    range: word_range,
                });
                true
            } else {
                false
            }
        } else {
            false
        };
        if sent {
            self.stamp_completion_request();
        } else {
            // Nothing will answer this round, so the auto flag must drop here or
            // auto-completion is dead for the whole session (one keystroke in a
            // serverless buffer whose CAPFs decline would jam it). Auto requests
            // also stay quiet — no "No LSP" echo per keystroke in text buffers.
            let was_auto = std::mem::take(&mut self.completion_auto_pending);
            if !was_auto {
                self.echo(NO_LSP_FOR_BUFFER, cx);
            }
        }
    }

    /// Open the completion popup from Scheme CAPF results. An empty item list
    /// means no CAPF produced anything, so fall back to LSP (so a buffer with a
    /// language server still completes when its CAPFs decline).
    pub(in crate::editor) fn apply_capf_result(
        &mut self,
        start: usize,
        end: usize,
        items: Vec<(String, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        // A reply computed against since-changed text (or another buffer) is
        // dropped outright — its range addresses bytes that no longer exist.
        let Some(range) = self.completion_reply_range(start, end) else {
            return;
        };
        if items.is_empty() {
            self.completion_at_point_lsp(cx);
            return;
        }
        let items = items
            .into_iter()
            .map(|(label, annotation)| CompletionItem {
                insert_text: label.clone(),
                label,
                detail: annotation,
                kind: None,
                documentation: None,
                additional_edits: Vec::new(),
                data: serde_json::Value::Null,
                resolved: true,
            })
            .collect();
        self.show_completion(items, range, cx);
    }

    pub(in crate::editor) fn show_completion(
        &mut self,
        items: Vec<CompletionItem>,
        word_range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let was_auto = std::mem::take(&mut self.completion_auto_pending);
        // A reply that lands after the user left the buffer's text — Esc to
        // evil Normal, or a prompt opened (`:`, M-x) — is dropped: the popup
        // is consulted before the minibuffer and the modal keymap for
        // Enter/Tab/arrows, so it would steal e.g. the RET of `:w`.
        // Auto-completion replies in Writer/prose mode are likewise dropped.
        if self.evil_intercepts()
            || self.minibuffer.is_some()
            || self.helm.is_some()
            || (was_auto && self.is_prose())
        {
            return;
        }
        if items.is_empty() {
            if !was_auto {
                self.echo("No completions", cx); // stay quiet for auto-triggers
            }
            return;
        }
        // Presentation is Scheme-configurable: an in-buffer popup (default) or
        // the minibuffer. `ProseElement` does not paint an in-buffer completion
        // popup, so explicit `M-i` in prose mode uses the visible minibuffer
        // instead of installing an invisible popup that would hijack Enter.
        let style = cx.global::<crate::settings::Settings>().completion_style();
        if style == crate::settings::CompletionStyle::Minibuffer || self.is_prose() {
            let prefix = self.active.buffer.slice_to_string(word_range.clone());
            self.completing_candidates = items.iter().map(|i| i.label.clone()).collect();
            self.completion_range = Some(word_range);
            self.open_minibuffer(
                "Complete: ",
                MinibufferPurpose::CompleteAtPoint,
                &prefix,
                cx,
            );
        } else {
            self.completion_popup = Some(CompletionPopup {
                items,
                anchor: word_range.start,
                selected: 0,
            });
            // Nothing survives the live prefix filter (the server matched a
            // different prefix than the anchor): the popup would render nothing
            // yet still capture Tab/RET/arrows, so don't keep it.
            if self.popup_filtered().is_empty() {
                self.completion_popup = None;
                if !was_auto {
                    self.echo("No completions", cx);
                }
                return;
            }
            self.completion_resolve_selected();
            cx.notify();
        }
    }
}
