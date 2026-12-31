//! Editor command dispatch for [`Editor`], extracted from the editor module for size.
//! These methods extend the same `Editor` type via an additional
//! `impl` block; cross-module entry points are `pub(super)`.

use std::path::PathBuf;

use gpui::{Context, SharedString, px};

use crate::mode::{Mode, ModeDef, ModeStack};
use crate::script::EditorCommand;
use crate::theme::Theme;
use highlights::highlight::Highlighter;

use super::*;

/// A category dispatcher: handles the commands it owns, handing any other back.
type CommandHandler =
    fn(&mut Editor, EditorCommand, &mut Context<Editor>) -> Result<(), EditorCommand>;

impl Editor {
    /// Apply a command, honoring a pending universal-argument (Emacs `C-u N`):
    /// a repeatable command runs `N` times (as one undo group for edits); others
    /// run once and the argument is discarded. Every command — from a key, a
    /// script, or an OS-special action — flows through here.
    pub(super) fn apply_command(&mut self, command: EditorCommand, cx: &mut Context<Self>) {
        match self.uarg.pending.take() {
            Some(n) if n > 1 && command.is_repeatable() => {
                self.status = SharedString::default();
                self.begin_undo_group();
                for _ in 0..n {
                    self.apply_command_once(command.clone(), cx);
                }
                self.end_undo_group();
            }
            // Commands that read the argument (`C-u C-SPC`) find it here.
            arg => {
                self.emacs.prefix_arg = arg;
                self.apply_command_once(command, cx);
                self.emacs.prefix_arg = None;
            }
        }
        self.reconcile_locks(cx);
    }

    /// Apply a single command exactly once.
    pub(super) fn apply_command_once(&mut self, command: EditorCommand, cx: &mut Context<Self>) {
        let yank_like = matches!(command, EditorCommand::Yank | EditorCommand::YankPop);
        self.dispatch_command(command, cx);
        self.last_was_yank = yank_like;
    }

    /// The category dispatchers, in routing order. Each `cmd_*` handler
    /// returns `Err(command)` for variants it does not own, so the command
    /// falls through to the next; the partition is exhaustive. Grid commands,
    /// and generic ones (undo, save, clipboard) that mean something else in a
    /// grid buffer, go first.
    const COMMAND_HANDLERS: &[CommandHandler] = &[
        Self::cmd_hex,
        Self::cmd_grid,
        Self::cmd_prose,
        Self::cmd_motion,
        Self::cmd_narrow,
        Self::cmd_edit,
        Self::cmd_view,
        Self::cmd_buffer,
        Self::cmd_window,
        Self::cmd_lsp,
        Self::cmd_completion,
        Self::cmd_helm,
        Self::cmd_evil,
        Self::cmd_overlay,
        Self::cmd_proc,
        Self::cmd_extras,
        Self::cmd_misc,
        Self::cmd_session,
        Self::cmd_multiplexer,
    ];

    /// Route a command to the first of [`Self::COMMAND_HANDLERS`] that owns it.
    fn dispatch_command(&mut self, mut command: EditorCommand, cx: &mut Context<Self>) {
        for handler in Self::COMMAND_HANDLERS {
            match handler(self, command, cx) {
                Ok(()) => return,
                Err(c) => command = c,
            }
        }
        debug_assert!(false, "unhandled editor command: {command:?}");
    }

    /// Cursor motion, selection, marks, and goto.
    fn cmd_motion(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            ForwardChar => {
                let o = self.active.buffer.next_grapheme(self.point());
                self.goto(o, cx);
            }
            BackwardChar => {
                let o = self.active.buffer.prev_grapheme(self.point());
                self.goto(o, cx);
            }
            NextLine => {
                let o = self.line_offset(1);
                self.goto(o, cx);
            }
            PreviousLine => {
                let o = self.line_offset(-1);
                self.goto(o, cx);
            }
            ForwardWord => {
                let o = self.active.buffer.forward_word(self.point());
                self.goto(o, cx);
            }
            ForwardWordStart => {
                let o = self.active.buffer.forward_word_start(self.point());
                self.goto(o, cx);
            }
            BackwardWord => {
                let o = self.active.buffer.backward_word(self.point());
                self.goto(o, cx);
            }
            BackwardWordStart => {
                let o = self.active.buffer.backward_word_start(self.point());
                self.goto(o, cx);
            }
            ForwardWordEnd => {
                let o = self.active.buffer.forward_word_end(self.point());
                self.goto(o, cx);
            }
            ForwardBigwordStart => {
                let o = self.active.buffer.forward_bigword_start(self.point());
                self.goto(o, cx);
            }
            BackwardBigwordStart => {
                let o = self.active.buffer.backward_bigword_start(self.point());
                self.goto(o, cx);
            }
            ForwardBigwordEnd => {
                let o = self.active.buffer.forward_bigword_end(self.point());
                self.goto(o, cx);
            }
            BeginningOfLine => {
                let o = self.active.buffer.line_range_at(self.point()).start;
                self.goto(o, cx);
            }
            EndOfLine => {
                let o = self.active.buffer.line_range_at(self.point()).end;
                self.goto(o, cx);
            }
            // Emacs leaves the mark where `M-<` / `M->` started.
            BeginningOfBuffer => {
                self.push_mark_quietly(self.point());
                self.goto(self.accessible().start, cx);
            }
            EndOfBuffer => {
                self.push_mark_quietly(self.point());
                self.goto(self.accessible().end, cx);
            }
            ExtendBackwardChar => {
                let o = self.active.buffer.prev_grapheme(self.point());
                self.select_to(o, cx);
            }
            ExtendForwardChar => {
                let o = self.active.buffer.next_grapheme(self.point());
                self.select_to(o, cx);
            }
            SetMark => self.set_mark_command(cx),
            EmacsInput(cmd) => self.emacs_input_command(cmd, cx),
            DeactivateMark => self.deactivate_mark(cx),
            RectangleMarkMode => self.rectangle_mark_mode(cx),
            ExchangePointAndMark => self.exchange_point_and_mark(cx),
            MarkWholeBuffer => self.mark_whole_buffer(cx),
            GotoLine(n) => {
                let last = self.active.buffer.line_count().saturating_sub(1);
                let offset = self.active.buffer.line_range(n.min(last)).start;
                self.move_to(offset, cx);
            }
            ScrollCursorToRow(row) => self.scroll_cursor_to_row(row, cx),
            // Scheme-supplied offsets: clamp AND floor to a char boundary, so a
            // byte-arithmetic position inside a multibyte char can't become a
            // point the rope later refuses to slice at.
            GotoChar(n) => {
                let offset = self.active.buffer.snap(n);
                self.move_to(offset, cx);
            }
            SelectTo(n) => {
                let offset = self.active.buffer.snap(n);
                self.select_to(offset, cx);
            }
            SetRegion { start, end } => {
                // Inverted ends are a backwards region: point at `end`.
                let (start, end) = (self.clamp_accessible(start), self.clamp_accessible(end));
                let range = self.active.buffer.clamp_range(start..end);
                self.active.mark_active = true;
                self.active.selected_range = range;
                self.active.selection_reversed = end < start;
                self.ensure_cursor_visible();
                cx.notify();
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Text insertion, deletion, kill ring, and undo.
    fn cmd_edit(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        // A special buffer (magit, dired, *Help*, …) is read-only: its text is
        // program-generated and its line/byte offsets back the mode's own
        // bookkeeping. Plain keys can't reach the buffer (the special-buffer key
        // layer swallows them) and neither can the IME, but the Emacs editing
        // CHORDS fall through to the global `fundamental` map — so without this
        // guard `C-k`, `C-y`, `C-w`, `M-d`, `C-t`, `C-o`, `cmd-v`, … would
        // happily rewrite a magit status buffer. Emacs answers with
        // "Buffer is read-only"; so do we. Programmatic primitives
        // (`replace-region`, `insert-at`, `delete-region`, `insert`) stay
        // allowed — that's how Scheme builds these buffers in the first place.
        // A *running* terminal buffer is special too, but there the clipboard
        // commands delegate to the PTY (cmd-v types into the shell) before ever
        // touching the rope, so they must not be refused here.
        // When a minibuffer read is open, Edit -> Paste / `clipboard-paste`
        // must paste into the prompt (single-line, keeping secrets off the kill
        // ring), even if the buffer behind the echo bar is read-only.
        if self.minibuffer.is_some() && matches!(command, ClipboardPaste) {
            self.mb_paste(false, cx);
            return Ok(());
        }
        if self.active.special.is_some()
            && self.active_running_terminal_id().is_none()
            && command.is_interactive_edit()
        {
            self.echo("Buffer is read-only", cx);
            return Ok(());
        }
        if self.rect_mark_redirect(&command, cx) {
            return Ok(());
        }
        match command {
            Insert(text) => self.insert_text(&text, cx),
            Newline => self.newline(cx),
            OpenLine => self.open_line(cx),
            IndentForTab => self.indent_for_tab(cx),
            IndentRegion => self.shift_lines(1, cx),
            OutdentRegion => self.shift_lines(-1, cx),
            ReindentRegion => self.reindent_region(cx),
            JsonPrettyPrintBuffer => self.json_pretty_print_buffer(cx),
            JsonPrettyPrintRegion => self.json_pretty_print_region(cx),
            DeleteChar => self.delete_char_forward(cx),
            DeleteBackwardChar => self.delete_char_backward(cx),
            TransposeChars => self.transpose_chars(cx),
            KillLine => self.kill_line(cx),
            KillWord => self.kill_word(cx),
            BackwardKillWord => self.backward_kill_word(cx),
            KillRegion => self.kill_region(cx),
            KillRingSave => self.kill_ring_save(cx),
            ClipboardCopy => self.clipboard_copy(cx),
            ClipboardCut => self.clipboard_cut(cx),
            ClipboardPaste => self.clipboard_paste(cx),
            ClipboardSet(text) => self.set_clipboard(&text, cx),
            Yank => self.yank(cx),
            YankPop => self.yank_pop(cx),
            Undo => self.undo(cx),
            Redo => self.redo(cx),
            UndoTreeDump(callback) => {
                let dump = self.undo_tree_dump();
                self.script.dispatch_action(&callback, Some(&dump));
            }
            DeleteRegion { start, end } => self.delete_region(start, end, cx),
            KillRegionBetween { start, end } => {
                let range = self.active.buffer.clamp_range(start..end);
                self.kill_range(range, cx)
            }
            ReplaceRegion { start, end, text } => self.replace_region(start, end, &text, cx),
            InsertAt { pos, text } => self.insert_at(pos, &text, cx),
            UndoBoundary => self.undo_boundary(),
            UndoAmalgamateBegin => self.undo_amalgamate = Some(self.undo_base()),
            UndoAmalgamateEnd => {
                if let Some(base) = self.undo_amalgamate.take() {
                    self.squash_undo_since(&base);
                    if let (Some(depth), Some(g)) = (base.grid, self.active.grid.as_deref_mut())
                        && self.active.name == base.buffer
                    {
                        g.squash_undo_since(depth);
                    }
                }
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Scrolling, toggles, and per-line decorations.
    fn cmd_view(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            ScrollUp => self.scroll_page(1, cx),
            ScrollDown => self.scroll_page(-1, cx),
            Recenter => self.recenter(cx),
            SetLineIcon(line, col, name) => {
                self.redirect_target()
                    .line_icons
                    .insert(line, vec![(col, SharedString::from(name), None)]);
                cx.notify();
            }
            AddLineIcon(line, col, name, face) => {
                let face = (!face.is_empty()).then(|| SharedString::from(face));
                self.redirect_target()
                    .line_icons
                    .entry(line)
                    .or_default()
                    .push((col, SharedString::from(name), face));
                cx.notify();
            }
            ClearLineIcons => {
                self.redirect_target().line_icons.clear();
                cx.notify();
            }
            SetGutterDot(line, face) => {
                self.redirect_target()
                    .gutter_dots
                    .insert(line, SharedString::from(face));
                cx.notify();
            }
            ClearGutterDots => {
                self.redirect_target().gutter_dots.clear();
                cx.notify();
            }
            SetLineImage {
                line,
                path,
                max_width,
            } => self.set_line_image(line, path, max_width, cx),
            ClearLineImages => {
                let redirected = self.redirect_index().is_some();
                let images = &mut self.redirect_target().line_images;
                if !images.is_empty() {
                    images.clear();
                    // Only the active buffer's rows moved under the cursor.
                    if !redirected {
                        self.ensure_cursor_visible();
                    }
                    cx.notify();
                }
            }
            GuardBufferUnchanged {
                name,
                tick,
                on_stale,
            } => {
                // Compare against the buffer this batch's decorations will land
                // on. A mismatch means the text (or the buffer under the batch)
                // changed after the script read its snapshot: the remaining
                // commands carry stale byte offsets, so the batch loop drops
                // them (`apply_script_outcome`) and the caller's `on_stale`
                // reschedules the repaint.
                let target = match self.redirect_index() {
                    Some(i) => &self.inactive[i],
                    None => &self.active,
                };
                let (cur_name, cur_tick) = (target.name.as_str(), target.buffer.tick());
                if cur_name != name || cur_tick != tick {
                    self.script_batch_stale = true;
                    if !on_stale.is_empty() {
                        self.publish_point();
                        self.script.dispatch_action(&on_stale, None);
                    }
                }
            }
            SetLineIndent { line, cols } => {
                let overlays = &mut self.redirect_target().overlays;
                if cols == 0 {
                    overlays.indents.remove(&line);
                } else {
                    overlays.indents.insert(line, cols);
                }
                overlays.wrap_rev = overlays.wrap_rev.wrapping_add(1);
                cx.notify();
            }
            ClearLineIndents => {
                let overlays = &mut self.redirect_target().overlays;
                if !overlays.indents.is_empty() {
                    overlays.indents.clear();
                    overlays.wrap_rev = overlays.wrap_rev.wrapping_add(1);
                    cx.notify();
                }
            }
            SetLineScale { line, scale } => {
                let overlays = &mut self.redirect_target().overlays;
                if scale <= 1.0 {
                    overlays.scales.remove(&line);
                } else {
                    overlays.scales.insert(line, scale);
                }
                overlays.wrap_rev = overlays.wrap_rev.wrapping_add(1);
                cx.notify();
            }
            ClearLineScales => {
                let overlays = &mut self.redirect_target().overlays;
                if !overlays.scales.is_empty() {
                    overlays.scales.clear();
                    overlays.wrap_rev = overlays.wrap_rev.wrapping_add(1);
                    cx.notify();
                }
            }
            GhostShow { text } => {
                // Anchored to point as of application (commands apply on the
                // foreground in order, so an edit queued after the show clears
                // it again — never a stale ghost). An empty string is a clear.
                self.active.ghost = (!text.is_empty()).then(|| GhostText {
                    at: self.point(),
                    text,
                });
                // Scroll a multi-line suggestion's reserved rows into view.
                self.ensure_cursor_visible();
                cx.notify();
            }
            GhostClear => {
                if self.active.ghost.take().is_some() {
                    cx.notify();
                }
            }
            GhostAccept => {
                // Only a *visible* ghost accepts (anchor == point); the text is
                // inserted as one ordinary edit, so undo treats the acceptance
                // as a single unit and `edit` clears the ghost itself.
                if let Some((at, text)) = self.ghost_at().map(|(at, t)| (at, t.to_string())) {
                    let cursor = self.edit(at..at, &text);
                    self.collapse_to(cursor);
                    self.ensure_cursor_visible();
                    cx.notify();
                }
            }
            ToggleLineNumbers => {
                // Toggle for the current buffer's major mode, so it mirrors
                // Emacs's per-mode `display-line-numbers-mode`.
                let major = self.active.modes.names().last().map(|s| s.to_string());
                let key = match &major {
                    Some(m) => format!("line-numbers:{m}"),
                    None => "line-numbers".to_string(),
                };
                let on = cx
                    .global::<crate::settings::Settings>()
                    .line_numbers_for(major.as_deref());
                self.toggle_setting(key, on, "Line numbers", cx);
            }
            ToggleScrollBar => {
                let on = cx.global::<crate::settings::Settings>().scroll_bar();
                self.toggle_setting("scroll-bar", on, "Scroll bar", cx);
            }
            ToggleBufferBevel => {
                let on = cx.global::<crate::settings::Settings>().buffer_bevel();
                self.toggle_setting("buffer-bevel", on, "Buffer bevels", cx);
            }
            ToggleModeLine | ToggleBufferHeader | ToggleModeLinePosition => {
                let next = match cx
                    .global::<crate::settings::Settings>()
                    .mode_line_position()
                {
                    crate::settings::ModeLinePosition::Top => {
                        crate::settings::ModeLinePosition::Bottom
                    }
                    crate::settings::ModeLinePosition::Bottom => {
                        crate::settings::ModeLinePosition::Top
                    }
                };
                cx.update_global::<crate::settings::Settings, _>(|s, _| {
                    s.set(
                        "mode-line-position".to_string(),
                        crate::settings::OptionValue::Str(next.as_str().to_string()),
                    );
                });
                self.script
                    .set_options(cx.global::<crate::settings::Settings>().snapshot());
                self.echo(
                    match next {
                        crate::settings::ModeLinePosition::Bottom => "Mode line moved to bottom",
                        crate::settings::ModeLinePosition::Top => {
                            "Mode line moved to buffer header"
                        }
                    },
                    cx,
                );
            }
            ToggleWordWrap => {
                // Toggle for the current buffer's major mode, mirroring Emacs's
                // per-mode `visual-line-mode`.
                let major = self.active.modes.names().last().map(|s| s.to_string());
                let key = match &major {
                    Some(m) => format!("word-wrap:{m}"),
                    None => "word-wrap".to_string(),
                };
                let on = cx
                    .global::<crate::settings::Settings>()
                    .word_wrap_for(major.as_deref());
                // Leaving word-wrap resets any horizontal scroll to a clean state.
                self.h_scroll_offset = px(0.);
                self.toggle_setting(key, on, "Word wrap", cx);
            }
            ToggleGitGutter => {
                let on = cx.global::<crate::settings::Settings>().magit_gutter();
                self.toggle_setting("magit-gutter", on, "Git gutter", cx);
                self.refresh_git_gutter(cx);
            }
            GitGutterRefresh => self.refresh_git_gutter(cx),
            ToggleElectricPair => {
                self.electric_pair = !self.electric_pair;
                self.echo(
                    format!(
                        "electric-pair-mode {}",
                        if self.electric_pair {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    ),
                    cx,
                );
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Buffer list, files, saving, and directory watching.
    fn cmd_buffer(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            FindFile => self.find_file_prompt(cx),
            OpenFile(path) => self.find_file(&path, cx),
            SwitchBuffer => {
                self.open_minibuffer(
                    "Switch to buffer: ",
                    MinibufferPurpose::SwitchBuffer,
                    "",
                    cx,
                );
            }
            SwitchToBufferNamed(name) => self.switch_to_buffer(&name, cx),
            NewEmptyBuffer => self.new_empty_buffer(cx),
            SwitchToBufferInTabGroup { tab_group_id, name } => {
                self.switch_to_buffer_in_tab_group(tab_group_id, &name, cx);
            }
            SwitchTabGroup(id) => self.switch_workspace_tab(id, cx),
            NewTabGroup => self.new_workspace_tab(cx),
            NewGridBuffer => self.new_grid_buffer(cx),
            OpenScratchBuffer => self.open_scratch_buffer(cx),
            CloseTabGroup => self.close_active_workspace_tab(cx),
            CloseTabGroupById(id) => self.close_workspace_tab(id, cx),
            NextTabGroup => self.next_workspace_tab(cx),
            PreviousTabGroup => self.previous_workspace_tab(cx),
            KillBufferNamed(name) => self.kill_buffer_named_confirming(&name, cx),
            KillBufferAndWindowNamed(name) => {
                self.kill_buffer_and_window_named_confirming(&name, cx);
            }
            RetargetFileBuffers(old, new) => self.retarget_file_buffers(&old, &new, cx),
            SetMajorMode(mode) => {
                // Buffer-local minor modes SURVIVE a major-mode switch (Emacs
                // parity): capture them and re-push on the rebuilt stack.
                let minors = self.active.modes.minor_modes_cloned();
                // A REGISTERED mode builds its stack from the ancestry
                // (fundamental → …ancestors… → mode): keymap resolution, mode
                // hooks and the grammar all inherit down the chain. An
                // unregistered name keeps the legacy behavior — the language
                // is the mode name when a grammar with that exact id exists,
                // else keymap only.
                let language: Option<String> = match self.mode_registry.get(&mode) {
                    Some(_) => {
                        // Deferred parent validation (Emacs allows forward
                        // references): a typo'd parent errors HERE, naming the
                        // parent, instead of silently building
                        // fundamental→child.
                        match self.mode_registry.build_stack_checked(&mode) {
                            Ok(stack) => {
                                self.active.modes = stack;
                                self.active.modes.active_language().map(str::to_string)
                            }
                            Err(msg) => {
                                self.echo(msg, cx);
                                return Ok(());
                            }
                        }
                    }
                    None => {
                        let language = Highlighter::for_language(&mode).map(|_| mode.clone());
                        // Switching TO fundamental must not stack a second
                        // fundamental entry on the base.
                        self.active.modes = if mode == "fundamental" {
                            ModeStack::fundamental()
                        } else {
                            let mut new_mode = Mode::new(&mode);
                            if let Some(l) = &language {
                                new_mode = new_mode.with_language(l.clone());
                            }
                            ModeStack::with_major(new_mode)
                        };
                        language
                    }
                };
                for m in minors {
                    self.active.modes.push(m);
                }
                if let Some(h) = language.as_deref().and_then(Highlighter::for_language) {
                    self.active.highlighter = Some(h);
                    self.parse_full();
                } else if mode == "anvil-repl-mode" {
                    // The ANVIL REPL displays Scheme, so highlight it in place — no
                    // need to swap to `macros-steel`, which would discard the
                    // anvil-repl keymap (RET → anvil-send-input) and kill the REPL.
                    //
                    // Drive the highlighter DIRECTLY rather than tagging the mode
                    // with a `language`: a mode language also feeds
                    // `active_language`, which `enable-lsp` keys off — so it would
                    // attach the builtin Steel LSP and lint the transcript (the
                    // `;; =>` scrollback isn't a program). The REPL introspects its
                    // live image instead (completion, doc, apropos — see
                    // steel-anvil).
                    self.active.highlighter = Highlighter::scheme();
                    self.parse_full();
                } else {
                    self.multiplexer_host_broadcast_highlights(self.active.id);
                }
                // Entering a mode runs its hooks (Emacs `run-mode-hooks`): a user's
                // `(add-hook "rust" …)` fires whether the buffer reached rust-mode
                // by file detection or `M-x rust-mode`, and `enable-lsp` brings up
                // the server for the now-active language. Idempotent — re-running
                // `fundamental`'s hooks is a no-op when nothing changed.
                self.active.hooks_ran = false;
                // Globalized minor modes re-decide after a major switch.
                self.active.globalized_ran.clear();
                self.run_mode_hooks_once(cx);
                cx.notify();
            }
            RegisterMode {
                name,
                parent,
                language,
            } => {
                // `""` is the wire encoding of "none" (see the variant doc).
                let parent = (!parent.is_empty()).then_some(parent);
                // `:language` default: the bare name when a grammar with that
                // exact id exists (the rust-mode → "rust" convention).
                let language = if language.is_empty() {
                    Highlighter::for_language(&name).map(|_| name.clone())
                } else {
                    Some(language)
                };
                self.mode_registry.register(
                    &name,
                    ModeDef {
                        parent,
                        language,
                        ..Default::default()
                    },
                );
            }
            RegisterMinorMode {
                name,
                lighter,
                init_value,
                global,
            } => {
                let first = self.mode_registry.get(&name).is_none();
                self.mode_registry.register(
                    &name,
                    ModeDef {
                        minor: true,
                        lighter: (!lighter.is_empty()).then_some(lighter),
                        init_value,
                        global,
                        ..Default::default()
                    },
                );
                // A `:global :init-value #t` mode is on from its FIRST
                // definition (re-evaluating the config must not undo a user
                // disable). No hooks: none can be attached yet.
                if global && init_value && first {
                    self.keymap.set_global_minor(&name, true);
                }
                cx.notify();
            }
            RegisterGlobalizedMinorMode {
                name,
                mode,
                turn_on,
            } => {
                self.globalized_minors.retain(|g| g.global != name);
                self.globalized_minors.push(GlobalizedMinor {
                    global: name,
                    mode,
                    turn_on,
                });
            }
            EnableMinorMode(name) => {
                self.set_minor_mode(&name, true);
                cx.notify();
            }
            DisableMinorMode(name) => {
                self.set_minor_mode(&name, false);
                cx.notify();
            }
            AddAutoMode { pattern, mode } => {
                // Replace-on-pattern: a reloaded config must not duplicate
                // entries. Later registrations shadow earlier ones (prepend).
                self.auto_modes.retain(|(p, _)| p != &pattern);
                self.auto_modes.insert(0, (pattern, mode));
            }
            SetSpecialMode(mode) => {
                if mode.is_empty() {
                    self.active.special = None;
                } else {
                    self.active.modes = ModeStack::with_major(Mode::new(&mode));
                    self.active.special = Some(mode);
                    self.active.modified = false;
                }
                cx.notify();
            }
            NextBuffer => self.next_buffer(cx),
            PreviousBuffer => self.previous_buffer(cx),
            SaveBuffer => self.save_buffer(cx),
            SaveSomeBuffers => self.save_some_buffers(cx),
            RevertBuffer => self.revert_buffer(cx),
            OpenFileOtherWindow(path) => self.open_file_other_window(path, cx),
            WriteFile(path) => self.write_file(&path, false, cx),
            RenameBuffer(name) => self.rename_buffer(&name, cx),
            InsertFile(path) => self.insert_file(&path, cx),
            FindFileOtherWindow(path) => self.find_file_other_window(&path, cx),
            SwitchToBufferOtherWindow(name) => self.switch_to_buffer_other_window(&name, cx),
            DisplayBuffer(name) => self.display_buffer(&name, cx),
            ToggleReadOnly => self.toggle_read_only(cx),
            KillBuffer => self.kill_buffer(cx),
            McpServerInfo => {
                self.flush_mcp_reconcile(cx);
                self.show_mcp_server_info(cx);
            }
            ServerEdit => self.server_edit(cx),
            InstallCli => self.run_cli_install(false, cx),
            UninstallCli => self.run_cli_install(true, cx),
            KillBufferAndWindow => self.kill_buffer_and_window(cx),
            Quit => self.quit(cx),
            SetExtension(ext, language) => {
                self.extensions.insert(ext, language);
            }
            WatchDirectories(owner, dirs) => {
                let dirs: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
                if dirs.is_empty() {
                    self.fs.owners.remove(&owner);
                } else {
                    self.fs.owners.insert(owner, dirs);
                }
                // Rebuild the flattened membership set, then sync the watcher.
                self.fs.dirs = self.fs.owners.values().flatten().cloned().collect();
                self.reconcile_watches(cx);
            }
            WatchTree(owner, dirs) => {
                let dirs: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
                if dirs.is_empty() {
                    self.fs.tree_owners.remove(&owner);
                } else {
                    self.fs.tree_owners.insert(owner, dirs);
                }
                self.fs.trees = self.fs.tree_owners.values().flatten().cloned().collect();
                self.reconcile_watches(cx);
            }
            RenderBuffer {
                name,
                mode,
                text,
                line_faces,
                quiet: false,
            } => self.render_buffer(name, mode, text, line_faces, cx),
            RenderBuffer {
                name,
                mode,
                text,
                line_faces,
                quiet: true,
            } => self.render_buffer_quiet(name, mode, text, line_faces, cx),
            AppendToBuffer { name, text } => self.append_to_buffer(name, text, cx),
            EditFileText { path, callback } => self.edit_file_text(path, callback, 0, cx),
            SetFileText { path, text } => self.set_file_text(path, text, cx),
            FontifyOrgBuffer(name) => self.fontify_org_buffer(name, cx),
            DiffBuffers { a, b, callback } => self.diff_buffers(&a, &b, &callback),
            BufferCopyLines {
                src,
                src_start,
                src_end,
                dst,
                dst_start,
                dst_end,
            } => self.buffer_copy_lines(&src, src_start, src_end, &dst, dst_start, dst_end, cx),
            BufferHighlightLines {
                name,
                start,
                end,
                face,
            } => self.buffer_highlight_lines(&name, start, end, face, cx),
            BufferClearHighlights { name } => self.buffer_clear_highlights(&name, cx),
            BufferLocalSet { key, value } => {
                self.active.locals.insert(key, value);
            }
            ReadFileName { prompt, callback } => {
                let initial = self.default_directory_input();
                self.open_minibuffer(
                    &prompt,
                    MinibufferPurpose::SchemeReadFile(callback),
                    &initial,
                    cx,
                );
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Window splits and the transient menu.
    fn cmd_window(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            SelectWindow(id) => self.select_pane(id, cx),
            Transient {
                title,
                columns,
                sticky,
            } => {
                self.multiplexer_client_dismiss_transient();
                self.open_transient(title, columns, sticky, cx);
            }
            TransientQuit => self.transient_quit(cx),
            SplitWindowBelow => self.split_window(SplitAxis::Vertical, cx),
            SplitWindowRight => self.split_window(SplitAxis::Horizontal, cx),
            SplitWindowTerminalRight => {
                self.split_window_with_terminal(SplitAxis::Horizontal, cx);
            }
            SplitWindowTerminalBelow => {
                self.split_window_with_terminal(SplitAxis::Vertical, cx);
            }
            SplitWindowRightRatio(ratio) => {
                self.split_window_ratio(SplitAxis::Horizontal, ratio as f32, cx)
            }
            ToggleWindowZoom => self.pane_header_toggle_zoom(self.selected_pane, cx),
            MoveWindowToSplit {
                source,
                target,
                zone,
            } => {
                if let Some(drop_zone) = DropZone::parse(&zone) {
                    self.move_pane_to_split(source, target, drop_zone, cx);
                } else {
                    self.echo(
                        format!(
                            "move-window-to-split: invalid side {zone:?} (expected left, right, top, or bottom)"
                        ),
                        cx,
                    );
                }
            }
            OtherWindow => self.other_window(cx),
            DeleteWindow => self.delete_window(cx),
            DeleteOtherWindows => self.delete_other_windows(cx),
            EnlargeWindow => self.resize_window(SplitAxis::Vertical, 0.05, cx),
            ShrinkWindow => self.resize_window(SplitAxis::Vertical, -0.05, cx),
            EnlargeWindowHorizontally => self.resize_window(SplitAxis::Horizontal, 0.05, cx),
            ShrinkWindowHorizontally => self.resize_window(SplitAxis::Horizontal, -0.05, cx),
            other => return Err(other),
        }
        Ok(())
    }

    /// Language server, xref, and tree-sitter requests.
    fn cmd_lsp(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            SetLsp(language, command, env) => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    let overridden = language.clone();
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.lsp_languages.insert(overridden);
                    });
                }
                if command.trim().is_empty() {
                    self.lsp_commands.remove(&language);
                    self.servers.remove(&language);
                } else {
                    self.lsp_commands
                        .insert(language, super::lsp_methods::LspCommand { command, env });
                }
            }
            SetLanguageId(ext, language_id) => {
                self.language_ids.insert(ext, language_id);
            }
            LspDefinition => self.lsp_goto("textDocument/definition", "definition", cx),
            LspDeclaration => self.lsp_goto("textDocument/declaration", "declaration", cx),
            LspTypeDefinition => {
                self.lsp_goto("textDocument/typeDefinition", "type definition", cx)
            }
            LspImplementation => self.lsp_goto("textDocument/implementation", "implementation", cx),
            LspReferences => self.lsp_references(cx),
            LspHover => self.lsp_hover(cx),
            LspSignatureHelp => self.lsp_signature_help(cx),
            LspDocumentSymbols => self.lsp_document_symbols(cx),
            LspCodeAction => self.lsp_code_action(cx),
            LspFormatBuffer => self.lsp_format(cx),
            LspRestart => self.lsp_restart(cx),
            LspCallHierarchyIncoming => {
                self.lsp_call_hierarchy(crate::lsp::CallDirection::Incoming, cx)
            }
            LspCallHierarchyOutgoing => {
                self.lsp_call_hierarchy(crate::lsp::CallDirection::Outgoing, cx)
            }
            LspPrepareRename => self.lsp_prepare_rename(cx),
            LspCodeLens => self.lsp_code_lens(cx),
            LspXrefVisit => self.lsp_xref_visit(cx),
            LspApplyCodeAction => self.lsp_apply_code_action(cx),
            LspRename(name) => self.lsp_rename(name, cx),
            LspWorkspaceSymbol(query) => self.lsp_workspace_symbol(query, cx),
            LspRequest {
                method,
                kind,
                params,
                callback,
            } => self.lsp_script_request(method, kind, params, callback, cx),
            LspGoto {
                uri,
                line,
                character,
            } => self.goto_file_position(uri, line, character, cx),
            LspApplyWorkspaceEdit(json) => self.lsp_apply_workspace_edit_json(json, cx),
            LspApplyTextEdits(json) => self.lsp_apply_text_edits_json(json, cx),
            XrefPushMarker => self.xref_push_marker(),
            XrefPopMarker => self.xref_pop_marker(cx),
            SetLspFormatOnSave(lang, on) => {
                if on {
                    self.lsp_format_on_save.insert(lang);
                } else {
                    self.lsp_format_on_save.remove(&lang);
                }
            }
            SetLspInitOptions(lang, json_str) => {
                let trimmed = json_str.trim();
                if trimmed.is_empty() {
                    self.lsp_init_options.remove(&lang);
                } else {
                    match serde_json::from_str::<serde_json::Value>(trimmed) {
                        Ok(val) => {
                            self.lsp_init_options.insert(lang, val);
                        }
                        Err(err) => {
                            self.echo(
                                format!("Invalid LSP init-options JSON for {lang}: {err}"),
                                cx,
                            );
                        }
                    }
                }
            }
            SetLspSettings(lang, json_str) => {
                let trimmed = json_str.trim();
                if trimmed.is_empty() {
                    self.lsp_settings.remove(&lang);
                } else {
                    match serde_json::from_str::<serde_json::Value>(trimmed) {
                        Ok(val) => {
                            if let Some(server) = self.servers.get_mut(&lang)
                                && server.ready
                            {
                                server.client.did_change_configuration(val.clone());
                            }
                            self.lsp_settings.insert(lang, val);
                        }
                        Err(err) => {
                            self.echo(format!("Invalid LSP settings JSON for {lang}: {err}"), cx);
                        }
                    }
                }
            }
            LspSemanticTokens(callback) => self.lsp_semantic_tokens(callback, cx),
            LspSemanticTokensRange(callback) => self.lsp_semantic_tokens_range(callback, cx),
            LspSemanticTokensDelta(callback) => self.lsp_semantic_tokens_delta(callback, cx),
            TreeSitterQuery { query, callback } => self.tree_sitter_query(query, callback),
            EnableLsp => self.maybe_start_lsp(cx),
            other => return Err(other),
        }
        Ok(())
    }

    /// In-buffer completion.
    fn cmd_completion(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            CompletionAtPoint => self.completion_at_point(cx),
            CompletionNext => self.completion_next(cx),
            CompletionPrevious => self.completion_previous(cx),
            CompletionAccept => self.completion_accept(cx),
            CompletionAbort => self.completion_abort(cx),
            AddCapf(function) => {
                if !self.capf_functions.contains(&function) {
                    self.capf_functions.push(function);
                }
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Helm narrowing UI.
    fn cmd_helm(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            Helm(specs) => {
                let sources = helm_sources_from_specs(specs);
                self.helm_open("Helm: ".to_string(), sources, String::new(), cx);
            }
            HelmFrom(initial, specs) => {
                let sources = helm_sources_from_specs(specs);
                self.helm_open("Helm: ".to_string(), sources, initial, cx);
            }
            HelmMx => self.helm_mx(cx),
            HelmNext => self.helm_next(cx),
            HelmPrevious => self.helm_previous(cx),
            HelmAccept => self.helm_accept(cx),
            HelmAbort => self.helm_abort(cx),
            HelmActions => self.helm_action_menu(cx),
            HelmToggleMark => self.helm_toggle_mark(cx),
            other => return Err(other),
        }
        Ok(())
    }

    /// Evil modal states, motions, and incremental search.
    fn cmd_evil(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            HelixMode => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.editing_mode = true;
                    });
                }
                self.helix_enable(cx);
            }
            HelixDisable => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.editing_mode = true;
                    });
                }
                self.helix_disable(cx);
            }
            HelixNormalState => self.helix_normal_state(cx),
            EvilMode => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.editing_mode = true;
                    });
                }
                self.evil_enable(cx);
            }
            EvilNormalState => self.evil_normal_state(cx),
            EvilInsertState => self.evil_insert_state(cx),
            EvilVisualState => self.evil_visual_state(cx),
            EvilVisualLineState => self.evil_visual_line_state(cx),
            EvilVisualInsert => self.evil_visual_insert(false, cx),
            EvilVisualAppend => self.evil_visual_insert(true, cx),
            EvilVisualBlockState => self.evil_visual_block_state(cx),
            EvilBlockInsert => self.evil_block_insert(false, cx),
            EvilBlockAppend => self.evil_block_insert(true, cx),
            EvilBlockDelete => self.evil_block_delete(cx),
            EvilBlockChange => self.evil_block_change(cx),
            EvilBlockYank => self.evil_block_yank(cx),
            EvilDisable => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.editing_mode = true;
                    });
                }
                self.evil_disable(cx);
            }
            EvilScrollDown => self.scroll_half(1, cx),
            EvilScrollUp => self.scroll_half(-1, cx),
            EvilSearchForward => self.evil_search_forward(cx),
            EvilSearchBackward => self.evil_search_backward(cx),
            EvilSearchNext => self.evil_search_next(cx),
            EvilSearchPrevious => self.evil_search_previous(cx),
            EvilPasteAfter => self.evil_paste(true, cx),
            EvilPasteBefore => self.evil_paste(false, cx),
            EvilReplaceChar => {
                // Arm replace-pending; the dispatcher captures the next key.
                // The arming command isn't what a macro / `.` should replay
                // (it would wait for a key) — key_evil_replace records the
                // resolved `(evil-replace-with "x")` in its place.
                self.unrecord_last_event();
                self.evil_replace_pending = true;
                self.evil_replace_count = self.prefix_count.max(1);
                self.status = "r-".into();
                cx.notify();
            }
            EvilReplaceWith(ch) => {
                self.evil_replace_count = self.prefix_count.max(1);
                self.evil_replace_char(&ch, cx);
            }
            ReadChar { prompt, callback } => {
                // Arm the capture; the key dispatcher feeds the next key to it.
                // If a keyboard macro is recording, drop the just-recorded
                // arming expr ("(evil-find-char-forward)"): replaying it would
                // re-arm the capture and hang waiting for a keystroke macro
                // playback can never provide. key_read_char records the
                // RESOLVED callback call in its place, so `f o` replays as one
                // self-contained command.
                self.unrecord_last_event();
                self.read_char_pending = Some(callback);
                self.status = prompt.into();
                cx.notify();
            }
            ReadKeyStart { prompt, callback } => {
                self.read_key_pending = Some(callback);
                self.status = prompt.into();
                cx.notify();
            }
            ReadKeyStop => {
                self.read_key_pending = None;
                cx.notify();
            }
            SetSearchQuery { query, forward } => {
                self.search_query = Some(query);
                self.evil_search_forward = forward;
            }
            SetCountAware(name) => {
                self.count_aware.insert(name);
            }
            CountRepeatStep => self.count_repeat_step(cx),
            ReplayStep => self.replay_step(cx),
            EvilRepeat => self.evil_repeat(cx),
            EvilBlockReplace(ch) => self.evil_block_replace(&ch, cx),
            HelixPasteAfter => self.helix_paste(true, cx),
            HelixPasteBefore => self.helix_paste(false, cx),
            EvilSetLinewise => {
                self.evil_yank_linewise = true;
                self.vim.registers.set_linewise_last(true);
            }
            EvilSetCharwise => {
                self.evil_yank_linewise = false;
                self.vim.registers.set_linewise_last(false);
            }
            EvilUseRegister(r) => self.evil_use_register(&r, cx),
            EvilInsertRegister(r) => self.evil_insert_register(&r, cx),
            EvilMacroRecord(r) => self.evil_macro_record(&r, cx),
            EvilMacroPlay(r) => self.evil_macro_play(&r, cx),
            EvilSetMark(r) => self.evil_set_mark(&r, cx),
            EvilGotoMark(r, exact) => self.evil_goto_mark(&r, exact, cx),
            SetJumpCommand(name) => {
                self.vim.jump_commands.insert(name);
            }
            EvilReselectVisual => self.evil_reselect_visual(cx),
            EvilEx(line) => self.run_ex_command(&line, cx),
            ReindentLines(first, last) => self.reindent_lines(first, last, cx),
            EvilExGotoLine(n) => self.evil_ex_goto_line(&n, cx),
            EvilJumpBackward => self.evil_jump(false, cx),
            EvilJumpForward => self.evil_jump(true, cx),
            WindmoveLeft => self.window_move(panes::Dir::Left, cx),
            WindmoveDown => self.window_move(panes::Dir::Down, cx),
            WindmoveUp => self.window_move(panes::Dir::Up, cx),
            WindmoveRight => self.window_move(panes::Dir::Right, cx),
            PreviousWindow => self.previous_window(cx),
            LastWindow => self.last_window(cx),
            TopLeftWindow => self.window_corner(false, cx),
            BottomRightWindow => self.window_corner(true, cx),
            BalanceWindows => self.balance_windows(cx),
            WinnerUndo => self.winner_undo(cx),
            WinnerRedo => self.winner_redo(cx),
            MaximizeWindowHeight => self.maximize_window(SplitAxis::Vertical, cx),
            MaximizeWindowWidth => self.maximize_window(SplitAxis::Horizontal, cx),
            MoveWindowFarLeft => self.move_window_far(panes::Dir::Left, cx),
            MoveWindowFarDown => self.move_window_far(panes::Dir::Down, cx),
            MoveWindowFarUp => self.move_window_far(panes::Dir::Up, cx),
            MoveWindowFarRight => self.move_window_far(panes::Dir::Right, cx),
            ExchangeWindow => self.exchange_window(cx),
            RotateWindowsDown => self.rotate_windows(true, cx),
            RotateWindowsUp => self.rotate_windows(false, cx),
            NewWindowBelow => self.new_window_buffer(SplitAxis::Vertical, cx),
            NewWindowRight => self.new_window_buffer(SplitAxis::Horizontal, cx),
            EvilExCommand => {
                // From Visual, the command line starts on the selected lines
                // (`:'<,'>`), and Visual ends — as in Vim.
                let visual = matches!(
                    self.evil,
                    EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
                ) && !self.modal_helix;
                if visual {
                    self.note_visual_exit();
                    self.evil_normal_state(cx);
                }
                let initial = if visual { "'<,'>" } else { "" };
                self.open_minibuffer(":", MinibufferPurpose::ExCommand, initial, cx);
            }
            IsearchForward => {
                if self.active_terminal_id().is_some() {
                    self.terminal_search_start(cx);
                } else {
                    self.isearch_start(Direction::Forward, cx);
                }
            }
            IsearchBackward => {
                if self.active_terminal_id().is_some() {
                    self.terminal_search_start(cx);
                } else {
                    self.isearch_start(Direction::Backward, cx);
                }
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Overlays, folds, faces, and text properties.
    fn cmd_overlay(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            OverlayFace { start, end, face } => {
                let t = self.redirect_target();
                let len = t.buffer.len();
                let (start, end) = (start.min(len), end.min(len));
                if start < end {
                    t.overlays
                        .faces
                        .push((start..end, SharedString::from(face)));
                    cx.notify();
                }
            }
            OverlayHide { start, end } => {
                let t = self.redirect_target();
                let len = t.buffer.len();
                let (start, end) = (start.min(len), end.min(len));
                if start < end {
                    t.overlays.hidden.push(start..end);
                    t.overlays.wrap_rev = t.overlays.wrap_rev.wrapping_add(1);
                    cx.notify();
                }
            }
            FoldLines {
                start_line,
                end_line,
            } => self.overlay_fold_lines(start_line, end_line, cx),
            UnfoldAll => self.overlay_unfold_all(cx),
            SetFoldMarker { line, open } => self.overlay_set_fold_marker(line, open, cx),
            ClearFoldMarkers => self.overlay_clear_fold_markers(cx),
            ClearOverlays => {
                let redirected = self.redirect_index().is_some();
                let overlays = &mut self.redirect_target().overlays;
                let rev = overlays.wrap_rev.wrapping_add(1);
                *overlays = Overlays {
                    wrap_rev: rev,
                    ..Overlays::default()
                };
                // Only the active buffer's folds/rows moved under the cursor.
                if !redirected {
                    self.ensure_cursor_visible();
                }
                cx.notify();
            }
            ClearOverlayFaces => {
                // Faces only — NOT hides. Several features (rainbow-delimiters,
                // LSP highlight) repaint their faces on every edit via this; if
                // it also cleared hides it would wipe another feature's
                // concealment (e.g. markdown/org heading markers). Clear hides
                // with `clear-overlay-hides`.
                self.redirect_target().overlays.faces.clear();
                cx.notify();
            }
            ClearOverlayFacesMatching(face) => {
                self.redirect_target()
                    .overlays
                    .faces
                    .retain(|(_, f)| f.as_ref() != face);
                cx.notify();
            }
            ClearOverlayFacesWithPrefix(prefix) => {
                self.redirect_target()
                    .overlays
                    .faces
                    .retain(|(_, f)| !f.starts_with(prefix.as_str()));
                cx.notify();
            }
            ClearOverlayHides => {
                let overlays = &mut self.redirect_target().overlays;
                overlays.hidden.clear();
                overlays.wrap_rev = overlays.wrap_rev.wrapping_add(1);
                cx.notify();
            }
            ClearLineSuffixes => {
                self.redirect_target().overlays.suffixes.clear();
                cx.notify();
            }
            PutTextProperty {
                start,
                end,
                key,
                value,
            } => {
                self.put_text_property(start, end, key, value);
            }
            SetLineSuffix { line, text, face } => {
                self.redirect_target()
                    .overlays
                    .suffixes
                    .insert(line, (text.into(), face.into()));
                cx.notify();
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Subprocesses, terminals, Anvil, and timers.
    fn cmd_proc(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            MakeProcess(args) => self.make_process(*args, cx),
            SendProcess { id, text } => self.send_to_process(id, &text, cx),
            KillProcess { id } => self.kill_process(id),
            SetProcessBuffer { id, name } => self.set_process_buffer(id, name),
            DapStart(args) => self.dap_start(*args, cx),
            DapConnect {
                id,
                host,
                port,
                on_message,
                on_exit,
            } => self.dap_connect(id, host, port, on_message, on_exit, cx),
            DapSend { id, message } => self.dap_send(id, &message),
            DapKill { id } => self.dap_kill(id),
            HttpStream(args) => self.http_stream(*args, cx),
            HttpStreamCancel { id } => self.http_stream_cancel(id),
            HttpRequest(args) => self.http_request(*args, cx),
            HttpServe(args) => self.http_serve(*args, cx),
            HttpServerStop { port } => self.http_server_stop(port),
            SocketConnectAsync {
                id,
                host,
                port,
                tls,
                on_data,
                on_close,
            } => self.socket_connect_async(id, host, port, tls, on_data, on_close, cx),
            SocketAsyncSend { id, hex } => self.socket_async_send(id, &hex),
            SocketAsyncClose { id } => self.socket_async_close(id),
            WsConnect {
                id,
                url,
                on_message,
                on_close,
            } => self.ws_connect(id, url, on_message, on_close, cx),
            WsSend { id, text } => self.ws_send(id, &text),
            WsClose { id } => self.ws_close(id),
            AnvilEval { source, on_result } => self.anvil.eval(&source, &on_result),
            AnvilInterrupt => self.anvil.interrupt(),
            AnvilReplOpen => self.anvil_repl_open(cx),
            AnvilSendInput => self.anvil_send_input(cx),
            AnvilHistory(older) => self.anvil_history(older, cx),
            AnvilReset => self.anvil.reset(),
            AnvilEvalDefun => {
                let text = self.active.buffer.full_text();
                match top_level_form_at(&text, self.point()) {
                    Some(r) => self.anvil.eval(text[r].trim(), "anvil-on-result-echo"),
                    None => self.echo("anvil: no top-level form at point", cx),
                }
            }
            AnvilTestFile => match self.active.path.clone() {
                Some(path) => {
                    // A clean slate, so the run can't pass on leftover state.
                    self.anvil.reset();
                    self.anvil_repl_open(cx);
                    self.anvil_repl_render(
                        &format!(";; --- {} in a fresh image ---\n", path.display()),
                        cx,
                    );
                    let form = format!(
                        "(load {})",
                        crate::script::steel_quote(&path.to_string_lossy())
                    );
                    self.anvil.eval(&form, anvil_repl::ANVIL_REPL_CALLBACK);
                }
                None => self.echo("anvil: buffer is not visiting a file", cx),
            },
            AnvilLoadFile => match &self.active.path {
                Some(path) => {
                    // `{:?}` renders a quoted, escaped Scheme string literal.
                    let form = format!(
                        "(load {})",
                        crate::script::steel_quote(&path.to_string_lossy())
                    );
                    self.anvil.eval(&form, "anvil-on-result-echo");
                }
                None => self.echo("anvil: buffer is not visiting a file", cx),
            },
            AnvilDoc => {
                let text = self.active.buffer.full_text();
                match symbol_at(&text, self.point()) {
                    Some(sym) => self
                        .anvil
                        .query(crate::anvil::AnvilQuery::Doc(sym), "anvil-on-describe"),
                    None => self.echo("anvil: no symbol at point", cx),
                }
            }
            AnvilMacroexpand => {
                let text = self.active.buffer.full_text();
                let form = match self.region() {
                    Some(r) => text.get(r).map(str::to_string),
                    None => top_level_form_at(&text, self.point()).map(|r| text[r].to_string()),
                };
                match form.filter(|f| !f.trim().is_empty()) {
                    Some(form) => self.anvil.query(
                        crate::anvil::AnvilQuery::Macroexpand(form),
                        "anvil-on-describe",
                    ),
                    None => self.echo("anvil: no form to expand", cx),
                }
            }
            AnvilApropos(pattern) => self.anvil.query(
                crate::anvil::AnvilQuery::Apropos(pattern),
                "anvil-on-describe",
            ),
            AnvilSignature => {
                let text = self.active.buffer.full_text();
                match symbol_at(&text, self.point()) {
                    Some(sym) => self
                        .anvil
                        .query(crate::anvil::AnvilQuery::Signature(sym), "anvil-on-eldoc"),
                    // No symbol under point: clear any stale eldoc. The auto
                    // refresh (post-command-hook) calls this on every cursor-line
                    // move, so silence — not "no symbol" — is the right response.
                    None => self.echo("", cx),
                }
            }
            MakeTerminal(args) => self.make_terminal(*args, cx),
            TerminalPrevPrompt => self.terminal_prev_prompt(cx),
            TerminalNextPrompt => self.terminal_next_prompt(cx),
            TerminalCopyLastOutput => self.terminal_copy_last_output(cx),
            TerminalOpenLastOutput => self.terminal_open_last_output(cx),
            TerminalSearch => self.terminal_search_start(cx),
            RunWithTimer { ms, callback } => self.run_with_timer(ms, callback, cx),
            other => return Err(other),
        }
        Ok(())
    }

    /// Snippets, multiple cursors, avy, modeline, and macros.
    fn cmd_extras(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            SnippetExpand(template) => self.snippet_expand(template, cx),
            SnippetNextField => self.snippet_step_field(1, cx),
            SnippetPrevField => self.snippet_step_field(-1, cx),
            AvyShowHints(records) => self.avy_show_hints(&records, cx),
            AvyClearHints => self.avy_clear_hints(cx),
            McAddBelow => self.mc_add_line(1, cx),
            McAddAbove => self.mc_add_line(-1, cx),
            McMarkNext => self.mc_mark_next(cx),
            McClear => self.mc_clear(cx),
            SetSelections(sels) => self.set_selections(sels, cx),
            SetModeLineSlot(key, value) => {
                self.set_mode_line_slot(key, value);
                cx.notify();
            }
            SetModeLineFormat(tokens) => {
                self.mode_line_format = parse_mode_line_format(tokens);
                cx.notify();
            }
            StartKbdMacro => self.start_kbd_macro(cx),
            EndKbdMacro => self.end_kbd_macro(cx),
            CallLastKbdMacro => self.call_last_kbd_macro(cx),
            other => return Err(other),
        }
        Ok(())
    }

    /// Scripting, settings, hooks, and prompts.
    fn cmd_misc(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use EditorCommand::*;
        match command {
            KeyboardQuit => self.keyboard_quit(cx),
            ExecuteExtendedCommand => {
                self.open_minibuffer("M-x ", MinibufferPurpose::ExecuteCommand, "", cx);
            }
            ListMessages => self.open_log_buffer("*Messages*", |e| &e.messages, cx),
            ListLspLog => self.open_log_buffer("*lsp-log*", |e| &e.lsp_log, cx),
            CheckForUpdates => self.check_for_updates(cx),
            InstallGrammar(args) => {
                // Empty strings are the Scheme wrapper's "use the default" sentinel.
                let non_empty = |s: String| (!s.is_empty()).then_some(s);
                self.install_grammar(
                    highlights::grammar::InstallSpec {
                        id: args.id,
                        repo: args.repo,
                        rev: args.rev,
                        extensions: args
                            .extensions
                            .split_whitespace()
                            .map(str::to_string)
                            .collect(),
                        symbol: non_empty(args.symbol),
                        subdir: non_empty(args.subdir),
                        highlights_path: None,
                    },
                    cx,
                );
            }
            EnterMacrosSteel => {
                // Drop diagnostics the previous server (e.g. plain `scheme`, which
                // doesn't know the editor API) already published for this buffer, so
                // its "unknown function" warnings clear immediately; the now-active
                // `macros-scheme` server republishes via the mode hook below.
                let uri = self.active_uri();
                self.diagnostics.remove(&uri);
                self.active.modes = scheme_mode_stack(true);
                // `macros-scheme` has no grammar of its own; it shares Scheme's,
                // exactly as `make_document` wires it for auto-detected files.
                self.active.highlighter = Highlighter::scheme();
                self.parse_full();
                // Re-run mode hooks so the `fundamental` `enable-lsp` hook brings
                // up the `macros-scheme` server for the now-active language
                // (idempotent: `maybe_start_lsp` skips an already-running server).
                self.active.hooks_ran = false;
                self.run_mode_hooks_once(cx);
                self.echo("Entered macros-steel mode".to_string(), cx);
                cx.notify();
            }
            SetOption(key, value) => {
                if self.evaluating_user_config
                    && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                {
                    let overridden = match key.as_str() {
                        "buffer-header" | "mode-line" => "mode-line-position".to_string(),
                        _ => key.clone(),
                    };
                    cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                        s.user_overrides.options.insert(overridden);
                    });
                }
                // Toggling auto-revert changes which buffer files we watch.
                let touched_auto_revert = key == "auto-revert";
                // The mcp-server* options start/stop/restart the MCP server.
                let touched_mcp = key.starts_with("mcp-server");
                // `server` starts/stops the edit server (src/server.rs).
                let touched_server = key == "server";
                let touched_term_clipboard = key == "terminal-clipboard-policy";
                let touched_term_cursor = key == "terminal-cursor-style";
                let notify_key = (!self.config_pending).then(|| key.clone());
                cx.update_global::<crate::settings::Settings, _>(|settings, _| {
                    settings.set(key, value);
                });
                self.script
                    .set_options(cx.global::<crate::settings::Settings>().snapshot());
                if let Some(ref k) = notify_key {
                    self.publish_point();
                    self.script
                        .dispatch_action("run-option-watchers", Some(k.as_str()));
                }
                if touched_term_clipboard {
                    let policy = crate::terminal::parse_clipboard_policy(
                        cx.global::<crate::settings::Settings>()
                            .terminal_clipboard_policy(),
                    );
                    for term in self.terminals.values() {
                        term.set_clipboard_policy(policy);
                    }
                }
                if touched_term_cursor {
                    let shape = crate::terminal::parse_cursor_shape(
                        cx.global::<crate::settings::Settings>()
                            .terminal_cursor_style(),
                    );
                    for term in self.terminals.values() {
                        term.set_cursor_shape(shape);
                    }
                }
                if touched_auto_revert {
                    self.reconcile_watches(cx);
                }
                if touched_mcp {
                    if self.mcp_reconcile_deferred {
                        self.mcp_reconcile_pending = true;
                    } else {
                        self.reconcile_mcp_server(cx);
                    }
                }
                self.sync_file_options(cx);
                if touched_server {
                    self.reconcile_server(true, cx);
                }
                cx.notify();
            }
            SaveOption(key, value) => {
                let entity_id = cx.entity_id();
                let overridden = cx
                    .try_global::<crate::gui_settings::GuiSettingsState>()
                    .is_some_and(|s| s.is_option_overridden(&key));
                crate::settings_window::apply_options_all_windows_except(
                    &[(key.as_str(), value)],
                    Some(entity_id),
                    cx,
                );
                self.sync_settings_from_global(Some(&key), cx);
                if overridden {
                    self.echo(
                        format!("Saved {key} (note: overridden by init.scm on restart)"),
                        cx,
                    );
                }
            }
            DefineOption(defined) => {
                let defined = *defined;
                let default_opt = defined.spec.default_option_value();
                let opt_key = defined.spec.key.clone();
                if cx.has_global::<crate::plugins::PluginRegistry>() {
                    cx.update_global::<crate::plugins::PluginRegistry, _>(|reg, _| {
                        reg.register_dynamic_option(defined);
                    });
                }
                if let Some(def_val) = default_opt {
                    let needs_seed = cx
                        .global::<crate::settings::Settings>()
                        .get_raw(&opt_key)
                        .is_none();
                    if needs_seed {
                        cx.update_global::<crate::settings::Settings, _>(|settings, _| {
                            settings.set(opt_key, def_val);
                        });
                        self.script
                            .set_options(cx.global::<crate::settings::Settings>().snapshot());
                    }
                }
                cx.notify();
            }
            DefineTabIcon(spec) => {
                let spec = *spec;
                let name = spec.name.clone();
                if let Err(err) = crate::tab_icons::register_custom_icon(spec) {
                    self.message(format!("define-icon \"{name}\": {err}"), cx);
                } else {
                    cx.notify();
                }
            }
            UndefineTabIcon(name) => {
                if crate::tab_icons::unregister_custom_icon(&name) {
                    cx.notify();
                }
            }
            SetBufferIcon(name) => {
                let trimmed = name.trim();
                self.redirect_target().tab_icon =
                    (!trimmed.is_empty()).then(|| trimmed.to_string());
                cx.notify();
            }
            SetBufferTabTier(tier_str) => {
                let trimmed = tier_str.trim();
                if trimmed.is_empty() {
                    self.redirect_target().tab_tier = None;
                    cx.notify();
                } else if let Some(tier) = crate::tab_icons::PluginTabTier::parse(trimmed) {
                    self.redirect_target().tab_tier = Some(tier);
                    cx.notify();
                } else {
                    self.message(
                        format!(
                            "set-buffer-tab-tier: unknown tier \"{trimmed}\" (expected primary, companion, or internal)"
                        ),
                        cx,
                    );
                }
            }
            DefineModeTabTier(mode, tier_str) => {
                let mode_trimmed = mode.trim();
                let tier_trimmed = tier_str.trim();
                if mode_trimmed.is_empty() {
                    self.message("define-mode-tab-tier: mode name cannot be empty", cx);
                } else if tier_trimmed.is_empty() {
                    crate::tab_icons::register_mode_tab_tier(mode_trimmed, None);
                    cx.notify();
                } else if let Some(tier) = crate::tab_icons::PluginTabTier::parse(tier_trimmed) {
                    crate::tab_icons::register_mode_tab_tier(mode_trimmed, Some(tier));
                    cx.notify();
                } else {
                    self.message(
                        format!(
                            "define-mode-tab-tier: unknown tier \"{tier_trimmed}\" (expected primary, companion, or internal)"
                        ),
                        cx,
                    );
                }
            }
            AddHook(mode, function) => {
                let list = self.hooks.entry(mode).or_default();
                if !list.contains(&function) {
                    list.push(function);
                }
            }
            RemoveHook(mode, function) => {
                if let Some(list) = self.hooks.get_mut(&mode) {
                    list.retain(|f| f != &function);
                }
            }
            RunHook(hook) => {
                self.run_hook(&hook);
            }
            EvalExpression => {
                self.open_minibuffer("Eval: ", MinibufferPurpose::EvalExpression, "", cx);
            }
            EvalBuffer => {
                let source = self.active.buffer.full_text();
                self.eval_interactive(&source, cx);
            }
            EvalLastSexp => {
                // With an active selection, evaluate the whole region (all forms,
                // top-to-bottom) like Emacs `eval-region`; otherwise fall back to
                // the single sexp before point (`eval-last-sexp`).
                match self.region_or_last_sexp() {
                    Some(source) => self.eval_interactive(&source, cx),
                    None => self.echo("Nothing to evaluate", cx),
                }
            }
            SetLispIndent { name, spec } => match LispIndent::parse(&spec) {
                Some(rule) => {
                    self.lisp_indent_rules.insert(name, rule);
                }
                None => self.echo(
                    format!(
                        "lisp-indent-rule: bad spec {spec:?} (body, function, clauses, or a number)"
                    ),
                    cx,
                ),
            },
            Structural(op) => self.structural(op, cx),
            EvalDefun => {
                let text = self.active.buffer.full_text();
                match top_level_form_at(&text, self.point()) {
                    Some(r) => self.eval_interactive(&text[r], cx),
                    None => self.echo("No top-level form at point", cx),
                }
            }
            AnvilEvalLastSexp => match self.region_or_last_sexp() {
                Some(source) => self.anvil.eval(&source, "anvil-on-result-echo"),
                None => self.echo("anvil: nothing to evaluate", cx),
            },
            Message(text) => self.echo(text, cx),
            DefineKey(mode, sequence, command) => {
                self.keymap.define(mode, sequence, format!("({command})"));
            }
            SetFace(face, color) => match crate::theme::parse_color(&color) {
                Some(c) => {
                    cx.update_global::<Theme, ()>(|theme, _| theme.set(face, c));
                    self.multiplexer_host_on_theme_changed(cx);
                    cx.notify();
                }
                None => self.echo(format!("Invalid color: {color}"), cx),
            },
            SetFaceBackground(face, color) => match crate::theme::parse_color(&color) {
                Some(c) => {
                    cx.update_global::<Theme, ()>(|theme, _| theme.set_background(face, c));
                    self.multiplexer_host_on_theme_changed(cx);
                    cx.notify();
                }
                None => self.echo(format!("Invalid color: {color}"), cx),
            },
            SetFaceFont(face, family) => {
                cx.update_global::<Theme, ()>(|theme, _| theme.set_font(face, family));
                self.multiplexer_host_on_theme_changed(cx);
                cx.notify();
            }
            SetFaceUnderline(face, on) => {
                cx.update_global::<Theme, ()>(|theme, _| theme.set_underline(face, on));
                self.multiplexer_host_on_theme_changed(cx);
                cx.notify();
            }
            SetFaceBold(face, on) => {
                cx.update_global::<Theme, ()>(|theme, _| theme.set_bold(face, on));
                self.multiplexer_host_on_theme_changed(cx);
                cx.notify();
            }
            SetFaceWavy(face, on) => {
                cx.update_global::<Theme, ()>(|theme, _| theme.set_wavy(face, on));
                self.multiplexer_host_on_theme_changed(cx);
                cx.notify();
            }
            // Checking and suggestions use NSSpellChecker's async request
            // APIs (the sync ones wedge inside a running NSApplication — see
            // src/spell.rs); learn/ignore are reply-less sends, run on worker
            // threads so a misbehaving XPC can never stall the UI.
            SpellCheck { text, callback } => {
                let handle = self.script.action_handle();
                crate::spell::request_check(text, move |issues| {
                    let formatted = crate::spell::format_issues(&issues);
                    handle.dispatch_action(&callback, Some(&formatted));
                });
            }
            SpellSuggest { word, callback } => {
                let handle = self.script.action_handle();
                crate::spell::request_suggestions(word, move |suggestions| {
                    handle.dispatch_action(&callback, Some(&suggestions.join("\n")));
                });
            }
            SpellLearnWord(word) => crate::spell::learn_async(word),
            ContextMenuSetProse(args) => self.context_menu_set_prose(*args, cx),
            LoadTheme(name) => match crate::runtime::theme_script(&name) {
                Some(source) => {
                    if self.evaluating_user_config
                        && cx.has_global::<crate::gui_settings::GuiSettingsState>()
                    {
                        cx.update_global::<crate::gui_settings::GuiSettingsState, _>(|s, _| {
                            s.user_overrides.theme = true;
                        });
                    }
                    // Clear the theme-owned faces, then apply the theme's set-face
                    // calls, so switching themes never leaves stale faces —
                    // while faces only a module or the config sets are kept.
                    let owned = crate::runtime::theme_face_names();
                    let theme_name = name.clone();
                    cx.update_global::<Theme, ()>(|theme, _| {
                        theme.clear_faces(|face| owned.contains(face));
                        theme.set_active_name(theme_name);
                    });
                    self.run_script(&source, cx);
                }
                None => self.echo(format!("No theme named {name}"), cx),
            },
            OpenSettings => {
                crate::settings_window::open_settings_window_async(cx);
            }
            ReadString {
                prompt,
                initial,
                callback,
            } => {
                self.open_minibuffer(
                    &prompt,
                    MinibufferPurpose::SchemeCallback(callback),
                    &initial,
                    cx,
                );
            }
            ReadPasswd {
                prompt,
                callback,
                on_cancel,
            } => {
                self.open_minibuffer(&prompt, MinibufferPurpose::SchemeCallback(callback), "", cx);
                if let Some(mb) = self.minibuffer.as_mut() {
                    mb.secret = Some(crate::secure_input::SecureInputGuard::new());
                    mb.on_cancel = on_cancel;
                }
            }
            CompletingRead {
                prompt,
                candidates,
                dynamic,
                initial,
                callback,
            } => {
                self.completing_candidates = candidates;
                match dynamic {
                    Some(function) => {
                        self.open_minibuffer(
                            &prompt,
                            MinibufferPurpose::SchemeCompletingDynamic(callback),
                            &initial,
                            cx,
                        );
                        // Seed the candidate list for the initial input.
                        self.helm_query_counter += 1;
                        let id = self.helm_query_counter;
                        self.mb_dynamic = Some((function.clone(), id));
                        self.script
                            .dispatch_candidates(usize::MAX, id, &function, &initial);
                    }
                    None => self.open_minibuffer(
                        &prompt,
                        MinibufferPurpose::SchemeCompleting(callback),
                        &initial,
                        cx,
                    ),
                }
            }
            YesOrNo {
                prompt,
                callback,
                sticky,
            } => {
                let prompt = format!("{prompt} (yes or no) ");
                self.open_minibuffer(&prompt, MinibufferPurpose::SchemeYesNo(callback), "", cx);
                if sticky && let Some(mb) = self.minibuffer.as_mut() {
                    mb.sticky = true;
                }
            }
            other => return Err(other),
        }
        Ok(())
    }

    /// Buffer Multiplexer host + client commands (`scheme/multiplexer.scm`).
    fn cmd_multiplexer(
        &mut self,
        command: EditorCommand,
        cx: &mut Context<Self>,
    ) -> Result<(), EditorCommand> {
        use crate::multiplexer::config::{
            AuthPolicyKind, SavedMultiplexerConfig, TransportMode, load_config, remove_host,
            save_config,
        };
        use crate::multiplexer::transport::AuthPolicy;
        use crate::multiplexer::transport::local_https::LocalHttpsTransport;
        use crate::multiplexer::{AccessLevel, multiplexer_state_dir, random_hex};
        use EditorCommand::*;

        fn parse_allowlist_entries(allowlist: &[String]) -> Vec<(String, AccessLevel)> {
            allowlist
                .iter()
                .filter_map(|item| {
                    let t = item.trim();
                    if t.is_empty() {
                        return None;
                    }
                    if let Some((id, lvl)) = t.rsplit_once(':') {
                        let access = match lvl {
                            "ro" | "read-only" => AccessLevel::ReadOnly,
                            "owner" => AccessLevel::Owner,
                            _ => AccessLevel::ReadWrite,
                        };
                        Some((id.to_string(), access))
                    } else {
                        Some((t.to_string(), AccessLevel::ReadWrite))
                    }
                })
                .collect()
        }

        fn parse_allowlist_csv(csv: &str) -> Vec<String> {
            csv.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        }

        fn build_auth_policy(
            cfg: &SavedMultiplexerConfig,
            owner_user_id: Option<u64>,
            owner_login: Option<String>,
            host_is_tagged: bool,
            existing_token: Option<String>,
        ) -> Result<AuthPolicy, String> {
            match cfg.auth_policy {
                AuthPolicyKind::TailnetAllowlist => Ok(AuthPolicy::TailnetAllowlist {
                    owner_user_id,
                    host_is_tagged,
                    entries: parse_allowlist_entries(&cfg.allowlist),
                    bearer_token: existing_token,
                }),
                AuthPolicyKind::Token => {
                    let token = match existing_token {
                        Some(t) if !t.is_empty() => t,
                        _ => random_hex(24)?,
                    };
                    Ok(AuthPolicy::Token {
                        token,
                        level: AccessLevel::Owner,
                    })
                }
                AuthPolicyKind::OwnerOnly => Ok(AuthPolicy::OwnerOnly {
                    owner_user_id,
                    owner_login,
                    host_is_tagged,
                    bearer_token: existing_token,
                }),
            }
        }

        /// Update the running host's live `AuthPolicy` in place while preserving
        /// resolved Tailscale owner identity and any existing bearer token.
        fn apply_live_policy(editor: &mut Editor, cfg: &SavedMultiplexerConfig) {
            let Some(host) = &editor.multiplexer_host else {
                return;
            };
            // LocalHttps always enforces bearer-token authentication (no Tailscale peer identity).
            if host.transport_mode == TransportMode::LocalHttps {
                return;
            }
            let (stored_uid, stored_login, stored_tagged) = {
                let sync = host.sync.lock().unwrap();
                (
                    sync.owner_user_id,
                    sync.owner_login.clone(),
                    sync.host_is_tagged,
                )
            };
            let auth = host.server.auth_handle();
            let mut guard = auth.lock().unwrap();
            let (uid, login, tagged, existing_tok) = match &*guard {
                AuthPolicy::OwnerOnly {
                    owner_user_id,
                    owner_login,
                    host_is_tagged,
                    bearer_token,
                } => (
                    stored_uid.or(*owner_user_id),
                    stored_login.or_else(|| owner_login.clone()),
                    stored_tagged || *host_is_tagged,
                    bearer_token.clone(),
                ),
                AuthPolicy::TailnetAllowlist {
                    owner_user_id,
                    host_is_tagged,
                    bearer_token,
                    ..
                } => (
                    stored_uid.or(*owner_user_id),
                    stored_login,
                    stored_tagged || *host_is_tagged,
                    bearer_token.clone(),
                ),
                AuthPolicy::Token { token, .. } => {
                    (stored_uid, stored_login, stored_tagged, Some(token.clone()))
                }
            };
            if let Ok(updated) = build_auth_policy(cfg, uid, login, tagged, existing_tok) {
                *guard = updated;
            }
        }

        let state_dir = multiplexer_state_dir();
        match command {
            MultiplexerHostStart { transport } => {
                let mut cfg = self.effective_multiplexer_config(cx);
                let requested = if !transport.trim().is_empty() {
                    TransportMode::parse(&transport)
                } else {
                    cfg.transport
                };
                if let Some(host) = &self.multiplexer_host
                    && host.transport_mode == requested
                    && let crate::multiplexer::transport::TransportStatus::Online {
                        base_url, ..
                    } = host.server.status()
                {
                    self.echo(
                        format!(
                            "multiplexer: already hosting on {base_url} (press [p] to pair or [x] to stop)"
                        ),
                        cx,
                    );
                    return Ok(());
                }
                cfg.transport = requested;
                // Persist only the selected transport mode onto disk config so
                // one-shot CLI overrides (`--multiplexer-name`, `--multiplexer-ephemeral`) are not saved.
                let mut persisted = load_config(&state_dir);
                persisted.transport = requested;
                let _ = save_config(&state_dir, &persisted);

                let host_name = if cfg.hostname.trim().is_empty() {
                    "macros".to_string()
                } else {
                    cfg.hostname.clone()
                };
                let auth_policy = match build_auth_policy(&cfg, None, None, false, None) {
                    Ok(p) => p,
                    Err(e) => {
                        self.echo(format!("multiplexer: failed to initialize auth: {e}"), cx);
                        return Ok(());
                    }
                };

                if cfg.transport == TransportMode::Tailnet {
                    let auth_key = std::env::var("MACROS_TAILSCALE_AUTHKEY")
                        .or_else(|_| std::env::var("TS_AUTHKEY"))
                        .ok()
                        .filter(|s| !s.trim().is_empty());

                    // Pre-create shared `auth_handle` and request channel BEFORE starting
                    // `TailnetTransport` so `on_owner` and `on_status` never race with startup!
                    let auth_handle = std::sync::Arc::new(std::sync::Mutex::new(auth_policy));
                    let auth_for_owner = auth_handle.clone();
                    let (req_tx, req_rx) = futures::channel::mpsc::unbounded();
                    let tx_for_status = req_tx.clone();
                    let tx_for_owner = req_tx.clone();

                    let ts_cfg = crate::multiplexer::transport::tailnet::TailnetConfig {
                        hostname: host_name.clone(),
                        control_url: cfg.control_url.clone(),
                        auth_key,
                        ephemeral: cfg.ephemeral,
                        state_dir: state_dir.clone(),
                        open_browser_on_auth: true,
                        on_status: Some(std::sync::Arc::new(move |_st| {
                            let _ = tx_for_status.unbounded_send(
                                super::multiplexer_host::MultiplexerHostRequest::StatusChanged,
                            );
                        })),
                        on_owner: Some(std::sync::Arc::new(move |uid, login, is_tagged| {
                            {
                                let mut guard = auth_for_owner.lock().unwrap();
                                match &mut *guard {
                                    AuthPolicy::OwnerOnly {
                                        owner_user_id,
                                        owner_login,
                                        host_is_tagged,
                                        ..
                                    } => {
                                        *owner_user_id = uid;
                                        *owner_login = login.clone();
                                        *host_is_tagged = is_tagged;
                                    }
                                    AuthPolicy::TailnetAllowlist {
                                        owner_user_id,
                                        host_is_tagged,
                                        ..
                                    } => {
                                        *owner_user_id = uid;
                                        *host_is_tagged = is_tagged;
                                    }
                                    AuthPolicy::Token { .. } => {}
                                }
                            }
                            let _ = tx_for_owner.unbounded_send(
                                super::multiplexer_host::MultiplexerHostRequest::OwnerResolved {
                                    user_id: uid,
                                    login,
                                    is_tagged,
                                },
                            );
                        })),
                        ..Default::default()
                    };
                    let tr = std::sync::Arc::new(
                        crate::multiplexer::transport::tailnet::TailnetTransport::start(ts_cfg),
                    );
                    let paired_tokens =
                        std::sync::Arc::new(crate::multiplexer::tokens::PairedTokenStore::load(
                            (!cfg.ephemeral).then(|| state_dir.clone()),
                        ));
                    self.start_multiplexer_host_with_tokens(
                        tr,
                        auth_handle,
                        paired_tokens,
                        TransportMode::Tailnet,
                        host_name.clone(),
                        (req_tx, req_rx),
                        cx,
                    );
                    self.echo(
                        format!(
                            "multiplexer: starting Tailscale device '{host_name}' (browser approval will open automatically)"
                        ),
                        cx,
                    );
                } else {
                    let bind_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
                    // Empty static token: paired device tokens in `tokens.json` handle auth
                    // across restarts cleanly (while keeping unauthenticated requests rejected).
                    let token_for_local = match auth_policy {
                        AuthPolicy::Token { .. } => auth_policy,
                        _ => AuthPolicy::Token {
                            token: String::new(),
                            level: AccessLevel::Owner,
                        },
                    };
                    let persist_dir = (!cfg.ephemeral).then_some(state_dir.as_path());
                    match LocalHttpsTransport::bind_with_state_dir(
                        bind_ip,
                        cfg.local_https_port,
                        None,
                        persist_dir,
                    ) {
                        Ok(tr) => {
                            let url = format!("https://127.0.0.1:{}", tr.local_addr().port());
                            let (req_tx, req_rx) = futures::channel::mpsc::unbounded();
                            let paired_tokens = std::sync::Arc::new(
                                crate::multiplexer::tokens::PairedTokenStore::load(
                                    persist_dir.map(Path::to_path_buf),
                                ),
                            );
                            self.start_multiplexer_host_with_tokens(
                                std::sync::Arc::new(tr),
                                std::sync::Arc::new(std::sync::Mutex::new(token_for_local)),
                                paired_tokens,
                                TransportMode::LocalHttps,
                                host_name,
                                (req_tx, req_rx),
                                cx,
                            );
                            self.echo(format!("multiplexer: hosting on {url}"), cx);
                        }
                        Err(e) => {
                            self.echo(format!("multiplexer: failed to start host: {e}"), cx);
                        }
                    }
                }
            }
            MultiplexerHostStop => {
                self.stop_multiplexer_host("stopped by user", cx);
                self.echo("multiplexer: host stopped", cx);
            }
            MultiplexerHostCreatePairing => {
                match self.multiplexer_host_create_pairing(AccessLevel::Owner, cx) {
                    Ok((p, _qr)) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(p.uri.clone()));
                        self.echo(
                        format!(
                            "multiplexer: pairing code {} ready (URI copied to clipboard, expires in 5m)",
                            p.code
                        ),
                        cx,
                    );
                        cx.notify();
                    }
                    Err(e) => {
                        self.echo(format!("multiplexer: {e}"), cx);
                    }
                }
            }
            MultiplexerHostRevokePairing => {
                self.multiplexer_host_revoke_pairing(cx);
                self.echo("multiplexer: pairing code revoked", cx);
            }
            MultiplexerHostRevokeToken(token_id) => {
                let (removed, kicked) = if let Some(host) = &self.multiplexer_host {
                    let removed = host.server.paired_tokens().revoke(&token_id);
                    let kicked = host.hub.kick_by_token_id(&token_id);
                    (removed, kicked)
                } else {
                    let removed =
                        crate::multiplexer::tokens::revoke_paired_token(&state_dir, &token_id)
                            .unwrap_or(false);
                    (removed, 0)
                };
                if removed {
                    let suffix = if kicked > 0 {
                        format!(" (disconnected {kicked} active session(s))")
                    } else {
                        String::new()
                    };
                    self.echo(
                        format!("multiplexer: revoked paired device {token_id}{suffix}"),
                        cx,
                    );
                } else {
                    self.echo(
                        format!("multiplexer: paired device '{token_id}' not found"),
                        cx,
                    );
                }
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostKickClient(client_id) => {
                if let Some(host) = &self.multiplexer_host {
                    host.hub.kick(client_id);
                    self.echo(format!("multiplexer: kicked client #{client_id}"), cx);
                    self.multiplexer_ui_changed(cx);
                }
            }
            MultiplexerHostSetAuthPolicy(policy) => {
                let mut cfg = load_config(&state_dir);
                cfg.auth_policy = AuthPolicyKind::parse(&policy);
                let _ = save_config(&state_dir, &cfg);
                apply_live_policy(self, &cfg);
                self.echo(format!("multiplexer: auth policy set to {policy}"), cx);
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostSetAllowlist(csv) => {
                let mut cfg = load_config(&state_dir);
                cfg.allowlist = parse_allowlist_csv(&csv);
                let _ = save_config(&state_dir, &cfg);
                apply_live_policy(self, &cfg);
                self.echo(format!("multiplexer: allowlist updated ({csv})"), cx);
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerHostSetBufferShared { name, shared } => {
                if let Some(id) = self.doc_by_name(&name).map(|d| d.id) {
                    if self.multiplexer_host_set_buffer_shared(id, shared, cx) {
                        let verb = if shared { "shared" } else { "hidden" };
                        self.echo(format!("multiplexer: buffer '{name}' {verb}"), cx);
                    } else {
                        self.echo("multiplexer: host is not running", cx);
                    }
                } else {
                    self.echo(format!("multiplexer: buffer '{name}' not found"), cx);
                }
            }
            MultiplexerConnect {
                alias,
                url,
                token,
                fingerprint,
                save,
            } => {
                self.multiplexer_connect(alias, url, token, fingerprint, save, cx);
            }
            MultiplexerPair { pair_uri, alias } => {
                self.multiplexer_pair_and_connect(pair_uri, alias, cx);
            }
            MultiplexerDisconnect(alias) => {
                self.multiplexer_disconnect(&alias, cx);
            }
            MultiplexerRemoveSavedHost(alias) => {
                let _ = remove_host(&state_dir, &alias);
                self.echo(format!("multiplexer: removed saved host '{alias}'"), cx);
                self.multiplexer_ui_changed(cx);
            }
            MultiplexerOpenRemoteBuffer { alias, remote_name } => {
                self.multiplexer_open_remote_buffer(&alias, &remote_name, cx);
            }
            MultiplexerOpenRemoteFile { alias, path } => {
                self.multiplexer_open_remote_file(&alias, &path, cx);
            }
            MultiplexerSpawnTerminal { alias, directory } => {
                let dir = (!directory.trim().is_empty()).then_some(directory);
                self.multiplexer_spawn_remote_terminal(&alias, dir, cx);
            }
            MultiplexerOpenMagit { alias, directory } => {
                let dir = (!directory.trim().is_empty()).then_some(directory);
                self.multiplexer_open_remote_magit(&alias, dir, cx);
            }
            MultiplexerFocusHost(alias) => {
                let target = alias.trim();
                self.multiplexer_set_focused_host(
                    (!target.is_empty()).then(|| target.to_string()),
                    cx,
                );
            }
            MultiplexerPromptAnswer(val) => {
                self.multiplexer_client_submit_prompt_response(val, cx);
            }
            MultiplexerSetConfigField { key, value } => {
                let mut cfg = load_config(&state_dir);
                match key.as_str() {
                    "transport" => cfg.transport = TransportMode::parse(&value),
                    "device-name" => cfg.hostname = value,
                    "auth-policy" => {
                        cfg.auth_policy = AuthPolicyKind::parse(&value);
                        apply_live_policy(self, &cfg);
                    }
                    "allowlist" => {
                        cfg.allowlist = parse_allowlist_csv(&value);
                        apply_live_policy(self, &cfg);
                    }
                    "local-port" => {
                        if let Ok(p) = value.parse::<u16>() {
                            cfg.local_https_port = p;
                        } else {
                            self.echo(format!("multiplexer: invalid port '{value}'"), cx);
                            return Ok(());
                        }
                    }
                    "control-url" => cfg.control_url = value,
                    "ephemeral" => cfg.ephemeral = value == "true" || value == "1",
                    "auto-start" => cfg.auto_start = value == "true" || value == "1",
                    "auto-reconnect" => cfg.auto_reconnect = value == "true" || value == "1",
                    "resize-policy" => {
                        cfg.resize_policy = crate::multiplexer::TerminalResizePolicy::parse(&value);
                        self.multiplexer_host_set_resize_policy(cfg.resize_policy, cx);
                    }
                    "exclude-patterns" => {
                        cfg.exclude_patterns = parse_allowlist_csv(&value);
                        if let Some(host) = &self.multiplexer_host {
                            host.sync.lock().unwrap().exclude_patterns =
                                cfg.exclude_patterns.clone();
                        }
                    }
                    _ => {
                        self.echo(format!("multiplexer: unknown config key '{key}'"), cx);
                        return Ok(());
                    }
                }
                let _ = save_config(&state_dir, &cfg);
                self.multiplexer_ui_changed(cx);
            }
            other => return Err(other),
        }
        Ok(())
    }
}

impl EditorCommand {
    /// Whether this command repeats under a universal-argument (Emacs `C-u N`).
    /// Limited to motions and simple edits, where "do it N times" is the meaning;
    /// modal/meta commands (`M-x`, eval, quit, toggles, …) run once regardless.
    pub(super) fn is_repeatable(&self) -> bool {
        use EditorCommand::*;
        matches!(
            self,
            ForwardChar
                | BackwardChar
                | NextLine
                | PreviousLine
                | ForwardWord
                | BackwardWord
                | ScrollUp
                | ScrollDown
                | EvilScrollUp
                | EvilScrollDown
                | DeleteChar
                | DeleteBackwardChar
                | KillWord
                | BackwardKillWord
                | KillLine
                | Newline
                | OpenLine
                | TransposeChars
                | Yank
                | Undo
                | Redo
        )
    }

    /// Whether this is an *interactive* text mutation — the kind a keybinding
    /// runs on "the text at point". These are refused in read-only special buffers
    /// (see `Editor::cmd_edit`). The explicitly-addressed primitives
    /// (`ReplaceRegion`, `DeleteRegion`, `InsertAt`, `KillRegionBetween`, `Insert`)
    /// are NOT listed: Scheme uses them to populate and rewrite these buffers, and
    /// no default keybinding reaches them.
    pub(super) fn is_interactive_edit(&self) -> bool {
        use EditorCommand::*;
        matches!(
            self,
            Newline
                | OpenLine
                | IndentForTab
                | IndentRegion
                | OutdentRegion
                | ReindentRegion
                | JsonPrettyPrintBuffer
                | JsonPrettyPrintRegion
                | DeleteChar
                | DeleteBackwardChar
                | TransposeChars
                | KillLine
                | KillWord
                | BackwardKillWord
                | KillRegion
                | ClipboardCut
                | ClipboardPaste
                | Yank
                | YankPop
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::script::EditorCommand::*;

    #[test]
    fn read_only_guard_covers_keybound_edits_only() {
        // Every editing chord `fundamental` binds is refused in a read-only
        // buffer: C-d, C-k, M-d, M-backspace, C-w, C-y, M-y, C-t, C-o, cmd-x,
        // cmd-v, plus RET/TAB.
        for c in [
            DeleteChar,
            KillLine,
            KillWord,
            BackwardKillWord,
            KillRegion,
            Yank,
            YankPop,
            TransposeChars,
            OpenLine,
            ClipboardCut,
            ClipboardPaste,
            Newline,
            IndentForTab,
            DeleteBackwardChar,
        ] {
            assert!(c.is_interactive_edit(), "{c:?} must be refused");
        }
        // Programmatic primitives still run — that is how Scheme builds and
        // rewrites these buffers.
        for c in [
            Insert("x".into()),
            InsertAt {
                pos: 0,
                text: "x".into(),
            },
            DeleteRegion { start: 0, end: 1 },
            ReplaceRegion {
                start: 0,
                end: 1,
                text: "x".into(),
            },
            KillRegionBetween { start: 0, end: 1 },
            KillRingSave,
            ClipboardCopy,
            Undo,
            Redo,
        ] {
            assert!(!c.is_interactive_edit(), "{c:?} must stay allowed");
        }
    }
}
