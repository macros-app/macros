//! Script command dispatch, tree-sitter query bridge, and keyboard macro playback for [`Editor`].

use gpui::Context;

use super::*;

impl Editor {
    // --- Command dispatch -------------------------------------------------

    /// Run a tree-sitter query over the active buffer's live parse tree and hand
    /// the captures to Steel `callback` as `"capture\tstart\tend\tkind"` records
    /// (one per line). The tree lives here on the UI thread; only the serialized
    /// result crosses to the engine thread. No grammar / uncompilable query →
    /// empty string (the callback decides what that means).
    pub(super) fn tree_sitter_query(&mut self, query: String, callback: String) {
        let records = self
            .active
            .highlighter
            .as_ref()
            .and_then(|h| h.query_captures(self.active.buffer.rope(), &query))
            .map(|caps| {
                caps.iter()
                    .map(|(name, start, end, kind)| format!("{name}\t{start}\t{end}\t{kind}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        self.script.dispatch_action(&callback, Some(&records));
    }

    /// Run a keybinding/interactive Steel expression. A bare `(builtin)` applies
    /// synchronously (instant motion, etc.); anything else (user functions,
    /// argument calls) is dispatched to the engine thread so a slow script can't
    /// freeze the UI — its commands arrive via `apply_script_outcome`.
    pub(super) fn run_script(&mut self, source: &str, cx: &mut Context<Self>) {
        // Vim-grammar commands with string arguments (`(evil-use-register
        // "a")`, …) apply synchronously, like builtins: the next keystroke or
        // replayed command depends on their state.
        if let Some(command) = vim::native_command(source) {
            self.apply_command(command, cx);
            return;
        }
        // When viewing a remote multiplexer buffer, route host-environment
        // keybound commands (such as `C-c b` -> `(compile)`, `M-!` ->
        // `(shell-command)`, `grep`, `test-run-*`, `dired`) to the server.
        if self.active.remote.is_some()
            && let Some(cmd_name) = source
                .trim()
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .map(str::trim)
            && !cmd_name.is_empty()
            && !cmd_name.contains(char::is_whitespace)
            && multiplexer_client::is_remote_keybound_command(cmd_name)
            && self.multiplexer_client_eval_command(cmd_name, Vec::new(), cx)
        {
            return;
        }
        if let Some(commands) = self.script.builtins_for(source) {
            // One builtin: apply directly (motions/edits manage their own undo).
            // A sequence: group it so the compound binding undoes as one unit.
            match <[EditorCommand; 1]>::try_from(commands) {
                Ok([command]) => self.apply_command(command, cx),
                Err(commands) => {
                    self.begin_undo_group();
                    for command in commands {
                        self.apply_command(command, cx);
                    }
                    self.end_undo_group();
                }
            }
            self.evil_clamp_cursor();
        } else {
            // Publish point so a command reading `(buffer-line)` /
            // `(current-buffer)` sees it as of this invocation. A pending
            // `C-u` reaches the Scheme command as `(prefix-count)` (Emacs's
            // `current-prefix-arg`: `C-u M-!` inserts the output) instead of
            // leaking onto the first builtin the command queues.
            let saved_count = self.prefix_count;
            let pending = self.uarg.pending.take();
            if let Some(n) = pending {
                self.prefix_count = usize::try_from(n).unwrap_or(0);
            }
            // …and as `(current-prefix-arg)`, which tells "no C-u" (#f) from
            // a typed count: published, then consumed.
            self.uarg.pending = pending;
            self.publish_point();
            self.uarg.pending = None;
            self.prefix_count = saved_count;
            self.script.dispatch(source, false);
            self.vim.went_async = true;
        }
    }

    /// Run a key-resolved command and, if recording a keyboard macro, append it
    /// (skipping the macro-control commands themselves).
    pub(super) fn dispatch_recorded(&mut self, expr: &str, cx: &mut Context<Self>) {
        self.record_event(MacroEvent::Command(expr.to_string()));
        self.run_script(expr, cx);
    }

    /// Run a modal binding under a typed count (`3dd`, `5G`, `3w`). Three cases:
    /// - a count-aware command (`set-count-aware!`) runs ONCE and reads the
    ///   count as `(prefix-count)` — `5G` means line 5, not "G five times";
    /// - a builtin repeats synchronously (each run sees the last one's result);
    /// - any other Scheme command repeats as a chain, each run dispatched after
    ///   the previous one applied (see [`CountRepeat`]).
    ///
    /// Either repeat form squashes its edits into ONE undo step, and kills
    /// after the first append, so `3dd` then `p` / `u` restore all three lines.
    pub(super) fn dispatch_counted(
        &mut self,
        expr: &str,
        count: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(n) = count else {
            self.dispatch_recorded(expr, cx);
            return;
        };
        // Record the count with the command, so replay re-runs `3dd`, not `dd`.
        self.record_event(MacroEvent::Counted(expr.to_string(), n));
        self.run_counted(expr, n, cx);
    }

    /// The unrecorded body of [`Self::dispatch_counted`] (macro replay calls
    /// it directly).
    pub(super) fn run_counted(&mut self, expr: &str, n: usize, cx: &mut Context<Self>) {
        // The command name: the call's first token (`(evil-macro-play "a")`).
        if self.count_aware.contains(vim::expr_head(expr)) {
            self.prefix_count = n;
            self.run_script(expr, cx);
            self.prefix_count = 0;
            return;
        }
        if n <= 1 {
            self.run_script(expr, cx);
            return;
        }
        let base = self.undo_base();
        if self.script.builtins_for(expr).is_some() {
            for i in 0..n {
                self.kill_append = i > 0;
                self.run_script(expr, cx);
            }
            self.kill_append = false;
            self.sync_appended_kill(cx);
            self.squash_undo_since(&base);
            return;
        }
        let source = format!("(begin {expr} (count-repeat-step))");
        self.count_repeat = Some(CountRepeat {
            source: source.clone(),
            total: n,
            done: 0,
            undo_base: base,
        });
        self.run_script(&source, cx);
    }

    /// `(count-repeat-step)` — the tail of each chained run: dispatch the next
    /// run against a fresh snapshot, or finish the chain.
    pub(super) fn count_repeat_step(&mut self, _cx: &mut Context<Self>) {
        let Some(r) = self.count_repeat.as_mut() else {
            return;
        };
        r.done += 1;
        if r.done >= r.total {
            let base = r.undo_base.clone();
            self.count_repeat = None;
            self.squash_undo_since(&base);
            return;
        }
        let source = r.source.clone();
        self.publish_point();
        self.script.dispatch(&source, false);
    }

    /// After kills were appended (`kill_append`), push the combined kill to the
    /// OS clipboard — otherwise the clipboard holds only the last piece, and
    /// the next `p` would adopt that piece as an "external" copy.
    pub(super) fn sync_appended_kill(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.kill_appended)
            && let Some(text) = self.kill_ring.last().cloned()
        {
            self.set_clipboard(&text, cx);
        }
    }

    /// Vim Normal state never rests the cursor past the last char of a line
    /// (only an empty line puts it on the line end). Motions like `$`/`l` and
    /// deletes at EOL can leave it there; pull it back one grapheme, so `$x`,
    /// `$a`, `p` act on the line's last char instead of the line break.
    pub(super) fn evil_clamp_cursor(&mut self) {
        if self.evil != EvilState::Normal
            || self.modal_helix
            || self.active.special.is_some()
            || self.active.mark_active
            || !self.active.selected_range.is_empty()
            || self.has_extra_cursors()
        {
            return;
        }
        let p = self.point();
        let line = self.active.buffer.line_range_at(p);
        if p == line.end && line.start < line.end {
            let prev = self.active.buffer.prev_grapheme(p);
            self.collapse_to(prev);
        }
    }

    // --- Keyboard macros --------------------------------------------------

    pub(super) fn start_kbd_macro(&mut self, cx: &mut Context<Self>) {
        self.vim.macro_register = None;
        self.macro_recording = Some(Vec::new());
        self.echo("Recording keyboard macro…", cx);
    }

    pub(super) fn end_kbd_macro(&mut self, cx: &mut Context<Self>) {
        if let Some(rec) = self.macro_recording.take() {
            // `qa … q` stores it in register a too (`qA` appends).
            if let Some(r) = self.vim.macro_register.take() {
                let lower = r.to_ascii_lowercase();
                let stored = self.vim.macros.entry(lower).or_default();
                if r.is_ascii_uppercase() {
                    stored.extend(rec.iter().cloned());
                } else {
                    *stored = rec.clone();
                }
                self.vim.last_macro_register = Some(lower);
            }
            self.last_macro = rec;
            self.echo("Keyboard macro defined", cx);
        }
    }

    pub(super) fn call_last_kbd_macro(&mut self, cx: &mut Context<Self>) {
        if self.last_macro.is_empty() {
            self.echo("No keyboard macro defined", cx);
            return;
        }
        // Replayed one command at a time, each against a fresh snapshot (see
        // `replay_events`).
        self.replay_events(self.last_macro.clone(), false, cx);
    }

    /// Mark startup config as fully applied, so plain keystrokes stop being
    /// swallowed (see `config_pending`). Called once the bundled scripts and the
    /// user's `init.scm` have been evaluated — including when that path errors,
    /// so a broken config can never wedge the keyboard.
    pub fn mark_config_loaded(&mut self, cx: &mut Context<Self>) {
        if self.config_pending {
            self.config_pending = false;
            cx.notify();
        }
    }

    /// Evaluate Steel synchronously and apply its commands in order. Used at
    /// startup, where config (keymaps, options, themes) must take effect before
    /// the editor is driven. Blocks the caller — fine before the UI is live.
    pub fn run_script_blocking(&mut self, source: &str, cx: &mut Context<Self>) {
        // Apply the commands accumulated before any error too (Emacs `init.el`
        // semantics) — a typo late in `init.scm` must not discard the
        // `(evil-mode)` / keymaps that ran before it.
        let (commands, error) = self.script.eval_collecting(source);
        self.with_deferred_mcp_reconcile(cx, |this, cx| {
            for command in commands {
                this.apply_command(command, cx);
            }
        });
        if let Some(err) = error {
            self.echo(format!("error: {err}"), cx);
        }
    }

    /// What `eval-last-sexp` evaluates: the active region (all its forms), else
    /// the complete datum before point. `None` when there is nothing.
    pub(super) fn region_or_last_sexp(&self) -> Option<String> {
        if let Some(region) = self.region() {
            return Some(self.active.buffer.slice_to_string(region));
        }
        let text = self.active.buffer.slice_to_string(0..self.point());
        last_sexp(&text).map(|range| text[range].to_string())
    }

    /// [`Self::run_script_blocking`] with a deadline, for the user's `init.scm`:
    /// startup waits on it from the UI thread, so a loop in the config must be
    /// interrupted rather than hang the editor.
    pub fn run_script_blocking_within(
        &mut self,
        source: &str,
        timeout: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        if cx.has_global::<crate::gui_settings::GuiSettingsState>() {
            cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|state, _| {
                state.user_overrides = crate::gui_settings::UserConfigOverrides::default();
            });
        }
        let (commands, error) = self.script.eval_collecting_within(source, timeout);
        self.evaluating_user_config = true;
        self.with_deferred_mcp_reconcile(cx, |this, cx| {
            for command in commands {
                this.apply_command(command, cx);
            }
        });
        self.evaluating_user_config = false;
        if let Some(err) = error {
            self.echo(format!("error in init.scm: {err}"), cx);
        }
    }

    /// The editor's active top-level editing mode (Emacs / Evil / Helix).
    pub(crate) fn editing_mode(&self) -> crate::gui_settings::EditingMode {
        if self.evil == EvilState::Disabled {
            crate::gui_settings::EditingMode::Emacs
        } else if self.modal_helix {
            crate::gui_settings::EditingMode::Helix
        } else {
            crate::gui_settings::EditingMode::Evil
        }
    }

    /// Switch editing mode without toggling (`quiet = true` suppresses echo
    /// area noise during startup or cross-window Settings broadcasts).
    pub(crate) fn set_editing_mode(
        &mut self,
        mode: crate::gui_settings::EditingMode,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        use crate::gui_settings::EditingMode;
        match mode {
            EditingMode::Emacs => {
                if self.modal_helix {
                    self.modal_helix = false;
                    if self.has_extra_cursors() {
                        self.mc_clear(cx);
                    }
                }
                self.evil = EvilState::Disabled;
                if !quiet {
                    self.echo("Emacs mode enabled", cx);
                }
                cx.notify();
            }
            EditingMode::Evil => {
                self.evil_enable(cx);
                if !quiet {
                    self.echo("Evil mode enabled", cx);
                }
            }
            EditingMode::Helix => {
                self.modal_helix = true;
                self.evil = EvilState::Normal;
                self.active.mark_active = false;
                if !quiet {
                    self.echo("Helix mode enabled", cx);
                }
                cx.notify();
            }
        }
    }

    /// Load a built-in theme synchronously (used when applying GUI settings at
    /// startup and when switching themes live from the Settings window).
    pub(crate) fn load_theme_blocking(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let Some(source) = crate::runtime::theme_script(name) else {
            return false;
        };
        let owned = crate::runtime::theme_face_names();
        cx.update_global::<Theme, ()>(|theme, _| {
            theme.clear_faces(|face| owned.contains(face));
            theme.set_active_name(name.to_string());
        });
        self.run_script_blocking(&source, cx);
        self.multiplexer_host_on_theme_changed(cx);
        cx.notify();
        true
    }

    /// Apply persisted GUI settings (`settings.json`). Called at startup right
    /// after bundled scripts and right before the user's `init.scm`.
    pub(crate) fn apply_gui_settings(
        &mut self,
        gui: &crate::gui_settings::GuiSettings,
        system_is_dark: bool,
        cx: &mut Context<Self>,
    ) {
        let builtin_theme = cx
            .try_global::<crate::gui_settings::GuiSettingsState>()
            .map(|s| s.builtin_theme_name().to_string())
            .unwrap_or_else(|| crate::gui_settings::DEFAULT_DARK_THEME.to_string());
        if let Some(theme) = gui.resolve_startup_theme(system_is_dark, &builtin_theme) {
            self.load_theme_blocking(theme, cx);
        }
        self.with_deferred_mcp_reconcile(cx, |this, cx| {
            for (key, value) in gui.option_entries() {
                this.apply_command(EditorCommand::SetOption(key, value), cx);
            }
        });
        if let Some(mode) = gui.editing_mode {
            self.set_editing_mode(mode, true, cx);
        }
        for (lang, cfg) in &gui.lsp_languages {
            self.apply_lsp_config(lang, cfg, cx);
        }
        if !gui.plugins.is_empty() {
            self.apply_gui_plugins(&gui.plugins, cx);
        }
    }

    /// Snapshot live LSP server configuration and runtime state for the
    /// Settings → Languages & LSP tab.
    pub(crate) fn lsp_status_snapshot(
        &self,
    ) -> HashMap<String, crate::lsp_catalog::LspRuntimeStatus> {
        let mut out = HashMap::new();
        for (lang, cmd) in &self.lsp_commands {
            let server = self.servers.get(lang);
            out.insert(
                lang.clone(),
                crate::lsp_catalog::LspRuntimeStatus {
                    command: cmd.command.clone(),
                    running: server.is_some_and(|s| !s.exited),
                    ready: server.is_some_and(|s| !s.exited && s.ready),
                    format_on_save: self.lsp_format_on_save.contains(lang),
                },
            );
        }
        for (lang, server) in &self.servers {
            out.entry(lang.clone())
                .or_insert_with(|| crate::lsp_catalog::LspRuntimeStatus {
                    command: String::new(),
                    running: !server.exited,
                    ready: !server.exited && server.ready,
                    format_on_save: self.lsp_format_on_save.contains(lang),
                });
        }
        out
    }

    /// Apply one language's GUI LSP config live by running `(lsp-language …)`.
    /// When enabled, starts the server immediately if the active buffer uses it.
    pub(crate) fn apply_lsp_config(
        &mut self,
        lang: &str,
        cfg: &crate::gui_settings::SavedLspConfig,
        cx: &mut Context<Self>,
    ) {
        let form = crate::lsp_catalog::lsp_language_scheme(lang, cfg);
        self.run_script_blocking(&form, cx);
        if cfg.enabled {
            if !self.config_pending && self.active_language().as_deref() == Some(lang) {
                self.maybe_start_lsp(cx);
            }
        } else {
            self.servers.remove(lang);
        }
        cx.notify();
    }

    /// Restart a specific language's running LSP server (if configured).
    pub(crate) fn restart_lsp_language(&mut self, lang: &str, cx: &mut Context<Self>) {
        self.servers.remove(lang);
        if self.active_language().as_deref() == Some(lang) {
            self.maybe_start_lsp(cx);
        }
        cx.notify();
    }

    /// Load GUI-managed plugins in topological dependency order.
    fn apply_gui_plugins(
        &mut self,
        plugins: &[crate::plugins::SavedPlugin],
        cx: &mut Context<Self>,
    ) {
        let mut manifests = HashMap::new();
        for plugin in plugins {
            let dir = crate::plugins::plugin_dir(plugin);
            let manifest = crate::plugins::load_manifest(&dir, &plugin.id);
            if plugin.enabled && dir.is_dir() {
                let _ = crate::plugins::register_manifest_icons(&plugin.id, &dir, &manifest);
            }
            if cx.has_global::<crate::plugins::PluginRegistry>() {
                cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                    reg.register_manifest(plugin.id.clone(), manifest.clone());
                    if !plugin.enabled {
                        reg.statuses
                            .insert(plugin.id.clone(), crate::plugins::PluginStatus::Disabled);
                    }
                });
            }
            for opt in &manifest.options {
                if let Some(def_val) = opt.default_option_value()
                    && cx
                        .global::<crate::settings::Settings>()
                        .get_raw(&opt.key)
                        .is_none()
                {
                    cx.update_global::<crate::settings::Settings, _>(|settings, _| {
                        settings.set(opt.key.clone(), def_val);
                    });
                }
            }
            manifests.insert(plugin.id.clone(), manifest);
        }
        self.script
            .set_options(cx.global::<crate::settings::Settings>().snapshot());

        for plugin in crate::plugins::order_plugins(plugins, &manifests) {
            let _ = self.load_gui_plugin(&plugin, cx);
        }
    }

    /// Load (or re-load) a single GUI-managed plugin into this editor window
    /// and update [`crate::plugins::PluginRegistry`].
    pub(crate) fn load_gui_plugin(
        &mut self,
        plugin: &crate::plugins::SavedPlugin,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let dir = crate::plugins::plugin_dir(plugin);
        let manifest = crate::plugins::load_manifest(&dir, &plugin.id);
        if dir.is_dir() {
            let _ = crate::plugins::register_manifest_icons(&plugin.id, &dir, &manifest);
        }
        if cx.has_global::<crate::plugins::PluginRegistry>() {
            cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                reg.register_manifest(plugin.id.clone(), manifest.clone());
            });
        }
        for opt in &manifest.options {
            if let Some(def_val) = opt.default_option_value()
                && cx
                    .global::<crate::settings::Settings>()
                    .get_raw(&opt.key)
                    .is_none()
            {
                cx.update_global::<crate::settings::Settings, _>(|settings, _| {
                    settings.set(opt.key.clone(), def_val);
                });
            }
        }
        self.script
            .set_options(cx.global::<crate::settings::Settings>().snapshot());

        let (resolved_dir, entry) = match crate::plugins::resolve_plugin_entry(plugin, &manifest) {
            Ok(v) => v,
            Err(err) => {
                if cx.has_global::<crate::plugins::PluginRegistry>() {
                    cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                        let status = if !dir.is_dir() {
                            crate::plugins::PluginStatus::NotInstalled
                        } else {
                            crate::plugins::PluginStatus::Failed(err.clone())
                        };
                        reg.statuses.insert(plugin.id.clone(), status);
                    });
                }
                return Err(err);
            }
        };

        let scheme = crate::plugins::plugin_load_scheme(plugin, &resolved_dir, &entry);
        let (commands, error) = self.script.eval_collecting(&scheme);
        for cmd in commands {
            self.apply_command(cmd, cx);
        }
        if let Some(err) = error {
            if cx.has_global::<crate::plugins::PluginRegistry>() {
                cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                    reg.statuses.insert(
                        plugin.id.clone(),
                        crate::plugins::PluginStatus::Failed(err.clone()),
                    );
                });
            }
            self.echo(format!("plugin {}: {err}", plugin.id), cx);
            cx.notify();
            return Err(err);
        }

        if cx.has_global::<crate::plugins::PluginRegistry>() {
            cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                reg.statuses
                    .insert(plugin.id.clone(), crate::plugins::PluginStatus::Loaded);
            });
        }
        cx.notify();
        Ok(())
    }

    /// Synchronize this window's script engine snapshot and option side-effects
    /// after the global [`crate::settings::Settings`] changed (e.g. from the
    /// Settings window).
    pub(crate) fn sync_settings_from_global(
        &mut self,
        touched_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.script
            .set_options(cx.global::<crate::settings::Settings>().snapshot());
        if !self.config_pending
            && let Some(key) = touched_key
        {
            self.publish_point();
            self.script
                .dispatch_action("run-option-watchers", Some(key));
        }
        if touched_key.is_none() || touched_key == Some("terminal-clipboard-policy") {
            let policy = crate::terminal::parse_clipboard_policy(
                cx.global::<crate::settings::Settings>()
                    .terminal_clipboard_policy(),
            );
            for term in self.terminals.values() {
                term.set_clipboard_policy(policy);
            }
        }
        if touched_key.is_none() || touched_key == Some("terminal-cursor-style") {
            let shape = crate::terminal::parse_cursor_shape(
                cx.global::<crate::settings::Settings>()
                    .terminal_cursor_style(),
            );
            for term in self.terminals.values() {
                term.set_cursor_shape(shape);
            }
        }
        if touched_key.is_none() || touched_key == Some("auto-revert") {
            self.reconcile_watches(cx);
        }
        if touched_key.is_none() || touched_key.is_some_and(|k| k.starts_with("mcp-server")) {
            self.reconcile_mcp_server(cx);
        }
        self.sync_file_options(cx);
        if touched_key.is_none() || touched_key == Some("server") {
            self.reconcile_server(true, cx);
        }
        cx.notify();
    }

    /// Synchronize this editor's ScriptEngine `authinfo.gpg` store with an
    /// unlock performed in the Settings window (never echoes or logs).
    pub(crate) fn sync_authinfo_unlock(&self, path: &str, gpg_cmd: &str, passphrase: &str) {
        let expr = format!(
            "(authinfo-unlock {} {} {})",
            crate::script::steel_quote(path),
            crate::script::steel_quote(gpg_cmd),
            crate::script::steel_quote(passphrase),
        );
        let _ = self.script.eval_collecting(&expr);
    }

    /// Lock this editor's ScriptEngine `authinfo.gpg` store and wipe session
    /// passwords in memory.
    pub(crate) fn sync_authinfo_lock(&self) {
        let _ = self.script.eval_collecting("(authinfo-lock)");
    }

    /// Execute a single [`EditorCommand`] directly from Rust UI callers (such as
    /// the Settings window's Multiplexer tab).
    pub(crate) fn run_editor_command(&mut self, cmd: EditorCommand, cx: &mut Context<Self>) {
        self.apply_command(cmd, cx);
    }

    /// Whether this editor window currently owns an active multiplexer host session.
    pub(crate) fn multiplexer_has_active_host(&self) -> bool {
        self.multiplexer_host.is_some()
    }

    /// Open (or create with a helpful template) `~/.config/macros/init.scm`.
    pub(crate) fn open_init_scm(&mut self, cx: &mut Context<Self>) {
        let dir = crate::runtime::config_directory();
        let path = dir.join("init.scm");
        if !path.exists() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&path, crate::gui_settings::INIT_SCM_TEMPLATE);
        }
        self.visit_files(&[path], cx);
    }

    /// Evaluate Steel source interactively (steel-mode): dispatch to the engine
    /// thread and echo the result (handled in `apply_script_outcome`).
    pub(super) fn eval_interactive(&mut self, source: &str, _cx: &mut Context<Self>) {
        self.script.dispatch(source, true);
    }

    // --- Key handling -----------------------------------------------------
}
