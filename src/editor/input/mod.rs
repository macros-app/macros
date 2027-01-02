//! Keyboard, mouse, scroll, and OS action handlers for [`Editor`], extracted from the editor module for size.
//! These methods extend the same `Editor` type via an additional
//! `impl` block; cross-module entry points are `pub(super)`.

use gpui::{Context, KeyDownEvent, Keystroke, SharedString, Window};

use crate::mode::{LEADER_KEYMAP, LeaderMatch};
use crate::script::EditorCommand;

mod mouse;

use super::*;

/// Emacs universal-argument (`C-u` / `M-<digit>`) reading state. While
/// `reading`, digit keys accumulate into `digits` and repeated `C-u` raises
/// `cu` (giving the 4/16/64 default). When a non-argument key follows, the
/// computed count lands in `pending` for the next command to consume as a
/// repeat count. The three reading fields reset together via
/// [`Editor::reset_uarg`].
#[derive(Default)]
pub(super) struct UargState {
    pub(super) reading: bool,
    pub(super) digits: Option<i64>,
    pub(super) cu: u32,
    pub(super) pending: Option<i64>,
}

/// Whether a modal key layer consumed the keystroke. `Yes` stops the router
/// (the layer already called `cx.stop_propagation()` if the event must not
/// reach the IME / OS); `No` hands the key to the next layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Handled {
    Yes,
    No,
}

/// Result of resolving a key sequence against a dedicated buffer-mode keymap
/// (such as `grid-mode` or `hex-mode`) and its optional modal overlay.
pub(super) enum ModalModeKey {
    Bound(String),
    Prefix,
    Miss,
}

impl Editor {
    /// Extract the command symbol name from a bound Scheme expression like
    /// `"(grid-down)"` or `"hex-forward-byte"`.
    pub(super) fn expr_command_name(expr: &str) -> &str {
        expr.trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .split(char::is_whitespace)
            .next()
            .unwrap_or("")
    }

    /// Resolve `sequence` against the active modal overlay (`<prefix>:<mode>`)
    /// when evil/helix is intercepting, then fall back to the base `mode` map.
    pub(super) fn resolve_modal_mode_key(&self, mode: &str, sequence: &str) -> ModalModeKey {
        let overlay = self
            .evil_intercepts()
            .then(|| format!("{}:{mode}", self.modal_collection_prefix()));
        for km in overlay.as_deref().into_iter().chain([mode]) {
            if let Some(expr) = self.keymap.resolve_mode(km, sequence) {
                return ModalModeKey::Bound(expr.to_string());
            }
            if self.keymap.is_prefix_mode(km, sequence) {
                return ModalModeKey::Prefix;
            }
        }
        ModalModeKey::Miss
    }

    /// Join `self.pending_keys` with `key` into `(pending, full_sequence)`.
    pub(super) fn modal_sequence_for(&self, key: &str) -> (String, String) {
        let pending = self.pending_keys.join(" ");
        let sequence = if pending.is_empty() {
            key.to_string()
        } else {
            format!("{pending} {key}")
        };
        (pending, sequence)
    }

    /// Accumulate a Vim/Helix numeric count prefix (`5G`, `3j`, `5l`) when
    /// modal editing is active, no prefix sequence is pending, and `plain` is
    /// a non-modified digit (`0` only after a nonzero digit).
    pub(super) fn try_modal_count_digit(
        &mut self,
        chord: &str,
        modal: bool,
        plain: bool,
        max_count: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if modal
            && self.pending_keys.is_empty()
            && plain
            && let Some(d) = chord.parse::<usize>().ok().filter(|&d| d < 10)
            && (d != 0 || self.modal_count.is_some())
        {
            let n = self.modal_count.unwrap_or(0).saturating_mul(10) + d;
            self.modal_count = Some(n.min(max_count));
            self.status = format!("{n}").into();
            cx.notify();
            cx.stop_propagation();
            return true;
        }
        false
    }

    /// Record a prefix chord and echo `<pretty>-` in the status area.
    pub(super) fn push_pending_prefix(
        &mut self,
        chord: String,
        sequence: &str,
        cx: &mut Context<Self>,
    ) {
        self.pending_keys.push(chord);
        self.status = format!("{}-", pretty_sequence(sequence)).into();
        cx.notify();
        cx.stop_propagation();
    }

    /// Finalize an in-progress Emacs universal-argument (`C-u N`) when an
    /// action key (arrows, Tab, Enter, …) arrives.
    pub(super) fn finish_pending_uarg(&mut self) {
        if self.uarg.reading {
            self.uarg.pending = Some(prefix_arg_value(self.uarg.digits, self.uarg.cu));
            self.reset_uarg();
        }
    }

    /// Whether `sequence` matches or starts a modal leader binding (`SPC f f`).
    pub(super) fn is_modal_leader_sequence(
        &self,
        ks: &Keystroke,
        sequence: &str,
        modal: bool,
    ) -> bool {
        modal
            && !ks.modifiers.platform
            && !matches!(
                self.keymap.resolve_leader(None, sequence),
                LeaderMatch::Miss
            )
    }

    /// Whether the active global/mode keymaps bind or prefix `sequence`.
    pub(super) fn is_global_key_sequence(&self, sequence: &str) -> bool {
        self.keymap.resolve(&self.active.modes, sequence).is_some()
            || self.keymap.is_prefix(&self.active.modes, sequence)
    }

    /// Handle a non-text key (Enter/Tab/Backspace/Delete) in a special buffer:
    /// resolve it against the buffer's keymap and run any binding. Returns
    /// whether the active buffer is special (so callers skip the edit fallback).
    pub(super) fn special_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.active.special.is_none() {
            return false;
        }
        // Escape ends a keyboard selection before the buffer sees it.
        if self.special_selecting() && key == "escape" {
            self.special_select_end(cx);
            return true;
        }
        if let Some(expr) = self
            .keymap
            .resolve(&self.active.modes, key)
            .map(str::to_string)
        {
            self.run_script(&expr, cx);
        }
        true // read-only: the key is consumed whether or not it was bound
    }

    /// In a NORMAL (editable) buffer, let an active mode rebind a special key
    /// (Enter/Tab) — Emacs's major modes do this (comint RET, etc.). Returns
    /// whether a binding ran; if not, the caller does the default edit.
    pub(super) fn mode_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match self
            .keymap
            .resolve(&self.active.modes, key)
            .map(str::to_string)
        {
            Some(expr) => {
                self.run_script(&expr, cx);
                true
            }
            None => false,
        }
    }

    /// Let the active modal keymap claim an OS-special key (Tab, Enter, the
    /// arrows, Home/End, Backspace, Delete).
    ///
    /// Those keys are bound as gpui actions, which dispatch BEFORE the raw
    /// key-down listener, so they never reach [`Editor::on_key_down`] and never
    /// reach the evil/helix keymaps. Without this hook `(define-key
    /// "evil-normal" "tab" …)` is silently dead: it resolves against a keymap
    /// nothing consults. Called first from each `act_*` handler, so a modal
    /// binding wins over the built-in behaviour; unbound falls through
    /// untouched, which keeps every default intact.
    ///
    /// Only consulted while the modal layer is intercepting, so this is inert
    /// under plain Emacs keys.
    pub(super) fn modal_action_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.evil_intercepts() || self.active.special.is_some() {
            return false;
        }
        let state = self.evil_keymap();
        match self
            .keymap
            .resolve_evil(state, &self.active.modes, key)
            .map(str::to_string)
        {
            Some(expr) => {
                self.dispatch_recorded(&expr, cx);
                true
            }
            None => false,
        }
    }

    /// One ASCII digit `0`–`9` if `key` is exactly that, else `None`.
    pub(super) fn ascii_digit(key: &str) -> Option<i64> {
        let mut chars = key.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_digit() => Some((c as u8 - b'0') as i64),
            _ => None,
        }
    }

    /// Handle a keystroke while reading (or about to start) a universal-argument.
    /// Returns `true` if the key was consumed as part of the argument (the caller
    /// stops here); `false` if the key should proceed to normal dispatch — in
    /// which case `self.uarg.pending` has been set so the command repeats.
    pub(super) fn handle_prefix_arg(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let only_ctrl = ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        let only_alt = ks.modifiers.alt && !ks.modifiers.control && !ks.modifiers.platform;
        let plain = !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        let digit = Self::ascii_digit(&ks.key);

        // `C-u`: begin reading, or multiply the running default by 4 (4, 16, …).
        if only_ctrl && ks.key == "u" {
            self.uarg.reading = true;
            self.uarg.digits = None;
            self.uarg.cu = self.uarg.cu.saturating_add(1);
            self.echo_prefix_arg(cx);
            return true;
        }

        if self.uarg.reading {
            // A digit (plain, or `M-<digit>`) extends the explicit number.
            if (plain || only_alt)
                && let Some(d) = digit
            {
                let acc = self
                    .uarg
                    .digits
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(d);
                self.uarg.digits = Some(acc);
                self.echo_prefix_arg(cx);
                return true;
            }
            // Any other key ends the argument: stash the count and fall through
            // so this key runs as the command.
            self.uarg.pending = Some(prefix_arg_value(self.uarg.digits, self.uarg.cu));
            self.reset_uarg();
            return false;
        }

        // Not yet reading: `M-<digit>` starts a digit-argument (Emacs).
        if only_alt && let Some(d) = digit {
            self.uarg.reading = true;
            self.uarg.digits = Some(d);
            self.uarg.cu = 0;
            self.echo_prefix_arg(cx);
            return true;
        }

        false
    }

    pub(super) fn reset_uarg(&mut self) {
        self.uarg.reading = false;
        self.uarg.digits = None;
        self.uarg.cu = 0;
    }

    /// Echo the argument being built in the status line, Emacs-style.
    pub(super) fn echo_prefix_arg(&mut self, cx: &mut Context<Self>) {
        let v = prefix_arg_value(self.uarg.digits, self.uarg.cu);
        self.status = format!("C-u {v}").into();
        cx.notify();
    }

    /// Mode-driven dispatch for `Ctrl-`/`Alt-` chords and prefix sequences.
    /// Plain printable keys are left to the IME (self-insert); OS-special keys
    /// (arrows, Backspace, …) are handled by GPUI actions in `main`.
    ///
    /// This is a pure router: each modal layer lives in its own `key_*` method,
    /// tried in precedence order. A layer returns [`Handled::Yes`] when it
    /// consumed the keystroke (having stopped propagation itself if the event
    /// must not reach the IME / OS) and [`Handled::No`] to pass it on. The final
    /// Emacs dispatch (`key_emacs`) is the catch-all.
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        if ks.key.is_empty() {
            return; // modifier-only press
        }

        // Any keystroke is cursor activity: keep the cursor solid and restart the
        // blink cycle (no-op timer when `cursor-blink` is off).
        self.reset_blink(cx);
        self.dispatch_keystroke(ks, cx);
        self.reconcile_locks(cx);
        self.anvil_eldoc_tick();
    }

    /// Route one keystroke through the modal layers (see [`Self::on_key_down`]);
    /// also how `:normal` feeds its keys.
    pub(super) fn dispatch_keystroke(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        // Escape cancels an in-progress pane title drag without modifying layout.
        if self.pane_drag.is_some() && ks.key == "escape" {
            self.pane_drag = None;
            cx.notify();
            return;
        }
        // Platform key aliases before any layer sees the keystroke:
        // - PC clipboard chords (C-Insert, S-Insert, S-Delete, and C-S-c /
        //   C-S-v off macOS) become cmd-c/x/v.
        // - Zoom chords (shift-cmd-=/+ on macOS; ctrl-=/+/shift-=/shift-+/-/0
        //   on Windows & Linux) become cmd-=/cmd--/cmd-0 so they zoom
        //   consistently across buffers, modal states, live terminals, and
        //   grids.
        // A user's own binding of the chord wins (e.g. `C-S-c C-S-c` →
        // mc-edit-lines), and mid-sequence keys are never rewritten.
        let alias = clipboard_alias(ks, cfg!(target_os = "macos"))
            .or_else(|| zoom_alias(ks, cfg!(target_os = "macos")))
            .filter(|_| {
                let chord = chord_string(ks);
                self.pending_keys.is_empty()
                    && self.keymap.resolve(&self.active.modes, &chord).is_none()
                    && !self.keymap.is_prefix(&self.active.modes, &chord)
            });
        let ks = alias.as_ref().unwrap_or(ks);
        // Precedence: startup gate → transient → helm → minibuffer → completion
        // popup → terminal → evil replace-pending → evil Normal/Visual → modal
        // leader → evil Insert → special-buffer chord overlay → special buffer →
        // universal argument → Emacs dispatch.
        let layers = [
            Self::key_config_pending,
            Self::key_sub_confirm,
            Self::key_context_menu,
            Self::key_titlebar_dropdown,
            Self::key_transient,
            Self::key_helm,
            Self::key_minibuffer,
            Self::key_completion_popup,
            Self::key_terminal,
            Self::key_evil_replace,
            Self::key_read_char,
            Self::key_read_key,
            Self::key_emacs_input,
            Self::key_evil_capture,
            Self::key_evil_modal,
            Self::key_grid,
            Self::key_hex,
            Self::key_leader,
            Self::key_evil_insert,
            Self::key_special_select,
            Self::key_special_chord_overlay,
            Self::key_special_buffer,
            Self::key_universal_argument,
            Self::key_named_binding,
        ];
        for layer in layers {
            if layer(self, ks, cx) == Handled::Yes {
                return;
            }
        }
        self.key_emacs(ks, cx);
    }

    /// Startup config hasn't been applied yet (the window may have been
    /// revealed by the load watchdog before `init.scm` finished). Swallow
    /// plain keys so they can't self-insert before `(evil-mode)` and the
    /// keymaps take effect; Ctrl/Alt/Cmd chords still pass (C-g, C-x C-c, …).
    fn key_config_pending(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.config_pending
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform
        {
            cx.stop_propagation();
            return Handled::Yes;
        }
        Handled::No
    }

    /// Right-click context menu: Escape / C-g dismiss, C-n / C-p step through
    /// enabled rows, and any other key dismisses without leaking into the buffer.
    fn key_context_menu(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if !self.context_menu_open() {
            return Handled::No;
        }
        let ctrl = ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        if ks.key == "escape" || (ctrl && ks.key == "g") {
            self.context_menu_close(cx);
        } else if ctrl && ks.key == "p" {
            self.context_menu_move(-1, cx);
        } else if ctrl && ks.key == "n" {
            self.context_menu_move(1, cx);
        } else {
            self.context_menu_close(cx);
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// The title-bar perspectives menu is modal while unfolded: Escape / C-g
    /// fold it, and the Emacs chords steer the search field (C-n/C-p move the
    /// selection, C-b/C-f/C-a/C-e the caret, C-d forward-deletes). Plain
    /// printable keys fall through to the IME, which routes them into the
    /// filter (like Helm); any other chord is swallowed so it can't reach the
    /// buffer under the menu. The OS-special keys (Enter, Backspace, arrows,
    /// Home/End, Tab) never reach this layer — they're bound as gpui actions,
    /// which dispatch before raw key-down listeners — so their dropdown
    /// routing lives in the `act_*` handlers below.
    fn key_titlebar_dropdown(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if !self.titlebar_dropdown_open() {
            return Handled::No;
        }
        let ctrl = ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform;
        if ks.key == "escape" || (ctrl && ks.key == "g") {
            self.titlebar_dropdown_close(cx);
        } else if ctrl && ks.key == "p" {
            self.titlebar_dropdown_move(-1, cx);
        } else if ctrl && ks.key == "n" {
            self.titlebar_dropdown_move(1, cx);
        } else if ctrl && ks.key == "b" {
            self.titlebar_dropdown_cursor_move(-1, cx);
        } else if ctrl && ks.key == "f" {
            self.titlebar_dropdown_cursor_move(1, cx);
        } else if ctrl && ks.key == "a" {
            self.titlebar_dropdown_cursor_set(0, cx);
        } else if ctrl && ks.key == "e" {
            self.titlebar_dropdown_cursor_set(usize::MAX, cx);
        } else if ctrl && ks.key == "d" {
            self.titlebar_dropdown_delete(cx);
        } else if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
            return Handled::Yes; // plain text: let the IME route it to the filter
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// A transient popup is modal: C-g / Escape close it; a row's key runs its
    /// command (the popup closes first); everything else is swallowed.
    fn key_transient(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.transient.is_none() {
            return Handled::No;
        }
        if (ks.modifiers.control && ks.key == "g") || ks.key == "escape" {
            self.transient_quit(cx);
        } else if let Some(command) = self
            .transient_command(&chord_string(ks))
            // Rows are declared with the glyph users see ("F"), but a shifted
            // letter arrives as "shift-f" — try the literal character too.
            .or_else(|| shifted_letter(ks).and_then(|k| self.transient_command(&k)))
        {
            // A sticky popup stays open after a row runs (the command re-opens
            // it to refresh, or calls `transient-quit`); a normal one closes
            // first so its command runs without the menu in the way.
            let sticky = self.transient_is_sticky();
            if !sticky {
                self.transient = None;
            }
            cx.notify();
            if !self.multiplexer_client_invoke_transient(&command, sticky) {
                // Transient rows store a bare command name (e.g. `magit-do-commit`);
                // wrap it in parens so it's *called*, not just evaluated to the
                // closure — the same convention `DefineKey` uses for keymaps.
                self.run_script(&format!("({command})"), cx);
            }
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// Helm is modal: C-g aborts, chords resolve against the Scheme `helm`
    /// keymap, any other Ctrl/Alt chord is swallowed, and plain text falls
    /// through to the IME (→ `helm_input`).
    fn key_helm(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.helm.is_none() {
            return Handled::No;
        }
        if ks.modifiers.control && ks.key == "g" {
            self.helm_abort(cx);
            cx.stop_propagation();
            return Handled::Yes;
        }
        let chord = chord_string(ks);
        if let Some(expr) = self.keymap.resolve_mode("helm", &chord).map(str::to_string) {
            self.run_script(&expr, cx);
            cx.stop_propagation();
            return Handled::Yes;
        }
        if ks.modifiers.control || ks.modifiers.alt {
            cx.stop_propagation();
        }
        Handled::Yes
    }

    /// While the minibuffer is open, C-g aborts it (Emacs); other chords are
    /// swallowed so they can't reach the main buffer. Plain and OS-special keys
    /// fall through to the IME / GPUI actions, which route to the minibuffer.
    /// Under evil ONLY, Escape also aborts, so the `:` ex prompt (and any other
    /// read) is dismissed with a single Esc (vim). In pure Emacs mode Escape is
    /// left alone — there it is the Meta prefix, and C-g is the canceller.
    fn key_minibuffer(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.minibuffer.is_none() {
            return Handled::No;
        }
        let close_sheet = self.is_close_confirm_sheet();
        let evil_escape = ks.key == "escape" && (self.evil != EvilState::Disabled || close_sheet);
        if (ks.modifiers.control && ks.key == "g") || evil_escape {
            self.mb_abort(cx);
            cx.stop_propagation();
        } else if close_sheet && ks.modifiers.control && !ks.modifiers.alt && ks.key == "n" {
            self.close_confirm_move(1, cx);
            cx.stop_propagation();
        } else if close_sheet
            && ((ks.modifiers.control && !ks.modifiers.alt && ks.key == "p")
                || (ks.key == "tab" && ks.modifiers.shift)
                || ks.key == "backtab")
        {
            self.close_confirm_move(-1, cx);
            cx.stop_propagation();
        } else if ks.key == "enter" || ks.key == "return" {
            // Plain `enter` normally triggers the `Newline` action before
            // `on_key_down`, but `shift-enter` (e.g. Shift still held after a
            // shifted password character) and `fn-enter` (keypad Enter) don't
            // match that bare binding and would otherwise fall through to the
            // OS IME and insert a literal newline into the prompt.
            if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                self.mb_submit(cx);
            }
            cx.stop_propagation();
        } else if close_sheet {
            if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                self.close_confirm_shortcut(&ks.key, cx);
            }
            cx.stop_propagation();
        } else if self.is_isearch() && ks.modifiers.control && ks.key == "s" {
            // C-s within isearch: repeat forward (Emacs).
            self.isearch_repeat(Direction::Forward, cx);
            cx.stop_propagation();
        } else if self.is_isearch() && ks.modifiers.control && ks.key == "r" {
            // C-r within isearch: repeat backward.
            self.isearch_repeat(Direction::Backward, cx);
            cx.stop_propagation();
        } else if self.is_isearch() && ks.modifiers.alt && !ks.modifiers.control && ks.key == "r" {
            // M-r within isearch: toggle regexp matching.
            self.isearch_toggle_regexp(cx);
            cx.stop_propagation();
        } else if self.is_terminal_search()
            && ks.modifiers.control
            && (ks.key == "s" || ks.key == "n")
        {
            self.terminal_search_step(1, cx);
            cx.stop_propagation();
        } else if self.is_terminal_search()
            && ks.modifiers.control
            && (ks.key == "r" || ks.key == "p")
        {
            self.terminal_search_step(-1, cx);
            cx.stop_propagation();
        } else if ks.modifiers.platform
            && ks.key == "v"
            && !ks.modifiers.control
            && !ks.modifiers.alt
        {
            self.mb_paste(false, cx); // cmd-v: the system clipboard
            cx.stop_propagation();
        } else if ks.modifiers.control && ks.key == "y" && !ks.modifiers.alt {
            self.mb_paste(true, cx); // C-y: yank (Emacs minibuffer)
            cx.stop_propagation();
        } else if ks.modifiers.alt && ks.key == "p" {
            self.mb_history(-1, cx); // M-p: older history
            cx.stop_propagation();
        } else if ks.modifiers.alt && ks.key == "n" {
            self.mb_history(1, cx); // M-n: newer history
            cx.stop_propagation();
        } else if ks.modifiers.control || ks.modifiers.alt {
            cx.stop_propagation();
        }
        Handled::Yes
    }

    /// While the completion popup is open, `Ctrl-`/`Alt-` chords resolve
    /// against the Scheme-defined `completion` keymap first (C-n/C-p/C-g, …).
    /// An unbound chord dismisses the popup and is then handled normally; plain
    /// text keys fall through to self-insert, which re-filters the popup.
    fn key_completion_popup(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.completion_popup.is_none() || !(ks.modifiers.control || ks.modifiers.alt) {
            return Handled::No;
        }
        let chord = chord_string(ks);
        if let Some(expr) = self
            .keymap
            .resolve_mode("completion", &chord)
            .map(str::to_string)
        {
            self.pending_keys.clear();
            self.run_script(&expr, cx);
            cx.stop_propagation();
            return Handled::Yes;
        }
        self.completion_popup = None; // dismiss; fall through to normal dispatch
        Handled::No
    }

    /// An embedded terminal grabs the keyboard: keys are translated to PTY
    /// bytes rather than editor commands. `C-x` stays the editor prefix (so
    /// window/buffer management still works), as does any in-progress prefix
    /// sequence, any chord listed in the `terminal-passthrough-keys` option, and
    /// a Ctrl/Alt chord that starts a modal leader sequence (the alt leader,
    /// `M-SPC` by default) — everything else (including C-c, arrows, C-r…) goes
    /// to the shell. Once the shell has exited the terminal is dead: it releases
    /// the keyboard so normal editor dispatch (M-x, C-x k, …) resumes in the
    /// leftover buffer.
    fn key_terminal(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        let Some(tid) = self.active_running_terminal_id() else {
            return Handled::No;
        };
        let passthrough = cx
            .global::<crate::settings::Settings>()
            .terminal_passthrough_keys()
            .to_string();
        if terminal_key_goes_to_editor(
            ks,
            !self.pending_keys.is_empty(),
            &passthrough,
            &self.keymap,
        ) {
            return Handled::No;
        }
        if let Some(event) = keystroke_to_event(ks) {
            self.terminal_send_key(tid, &event, cx);
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// Vim `r`: while replace-pending is armed (by `evil-replace-char`), the
    /// very next keystroke is consumed as the literal replacement character —
    /// it must NOT reach the evil keymap, or `r` followed by `x`/`d`/… would
    /// run that command instead of overwriting with the letter. A printable key
    /// overwrites the char under the cursor; any other chord (Escape, a
    /// Ctrl/Alt combo, …) cancels with no edit, matching vim.
    fn key_evil_replace(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if !self.evil_replace_pending {
            return Handled::No;
        }
        self.evil_replace_pending = false;
        self.status = SharedString::default();
        let is_text = ks.key_char.is_some()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform;
        if is_text && let Some(ch) = ks.key_char.clone() {
            let n = self.evil_replace_count;
            let expr = format!("(evil-replace-with {})", super::vim::steel_quote(&ch));
            self.record_event(if n > 1 {
                MacroEvent::Counted(expr, n)
            } else {
                MacroEvent::Command(expr)
            });
            self.evil_replace_char(&ch, cx);
        }
        cx.notify();
        cx.stop_propagation();
        Handled::Yes
    }

    /// While a `read-char` capture is armed (vim `f`/`t`/`F`/`T` and friends,
    /// via the Scheme `read-char` primitive), the very next printable keystroke
    /// is passed to the armed callback instead of the keymap — same contract as
    /// `r` above. Any other chord (Escape, a Ctrl/Alt combo, …) cancels the
    /// capture with no call, matching vim.
    fn key_read_char(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        let Some(callback) = self.read_char_pending.take() else {
            return Handled::No;
        };
        self.status = SharedString::default();
        let is_text = ks.key_char.is_some()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform;
        if is_text && let Some(ch) = ks.key_char.clone() {
            // A recording macro gets the RESOLVED call — the arming expr was
            // dropped when ReadChar applied (see the ReadChar dispatch), so
            // replay runs `(callback "<char>")` directly instead of re-arming
            // a capture that playback could never satisfy.
            let quoted = super::vim::steel_quote(&ch);
            self.record_event(MacroEvent::Command(format!("({callback} {quoted})")));
            // The engine passes `ch` as the callback's argument verbatim (no
            // source-string interpolation), so quotes/backslashes are safe.
            self.script.dispatch_action(&callback, Some(&ch));
        }
        cx.notify();
        cx.stop_propagation();
        Handled::Yes
    }

    /// While a sticky `read-key-start` capture is armed (query-replace), EVERY
    /// keystroke goes to its Scheme callback: printable keys as the character
    /// itself, anything else as its chord name (`"escape"`, `"ctrl-g"`, …).
    /// The OS-special keys (RET, DEL, TAB, arrows) arrive via the `act_*`
    /// handlers instead — see [`read_key_action`](Self::read_key_action).
    fn key_read_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        let Some(callback) = self.read_key_pending.clone() else {
            return Handled::No;
        };
        let is_text = ks.key_char.is_some()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform;
        let key = match ks.key_char.clone() {
            Some(ch) if is_text => ch,
            _ => chord_string(ks),
        };
        self.deliver_read_key(&callback, &key, cx);
        cx.stop_propagation();
        Handled::Yes
    }

    /// The `act_*` (gpui action key) side of [`key_read_key`](Self::key_read_key):
    /// when a capture is armed and no modal surface (minibuffer, Helm, …) owns
    /// the key, hand `key` to the callback and report it consumed.
    pub(super) fn read_key_action(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.minibuffer.is_some()
            || self.helm.is_some()
            || self.transient.is_some()
            || self.titlebar_dropdown_open()
        {
            return false;
        }
        if self.emacs_input_action_key(key, cx) {
            return true; // C-q TAB / C-q RET
        }
        let Some(callback) = self.read_key_pending.clone() else {
            return false;
        };
        self.deliver_read_key(&callback, key, cx);
        true
    }

    /// Pass `key` to the read-key callback against a fresh snapshot. Escape and
    /// C-g also disarm the capture (after delivery), so a Scheme error mid-
    /// dialog can't leave every key swallowed.
    fn deliver_read_key(&mut self, callback: &str, key: &str, cx: &mut Context<Self>) {
        if key == "escape" || key == "ctrl-g" {
            self.read_key_pending = None;
        }
        self.status = SharedString::default();
        self.publish_point();
        self.script.dispatch_action(callback, Some(key));
        cx.notify();
    }

    /// Evil Normal/Visual: the evil keymap is consulted FIRST for every chord,
    /// so it can override ANY Emacs default — plain keys, Ctrl/Alt chords, and
    /// multi-key sequences alike. An evil binding wins; an evil prefix pends
    /// (`g g`, leader `space …`, or a user-defined `C-x …`). Otherwise a plain
    /// key is evil-owned, so an unbound one is a no-op (vim doesn't self-insert
    /// in normal/visual) — UNLESS it continues an Emacs prefix already in
    /// progress (so `C-x b`, `C-x k`, … still work); a Ctrl/Alt chord evil
    /// doesn't bind falls through to the Emacs dispatch, so unshadowed
    /// `C-x C-s`, `C-g`, `M-x`, … keep working. Platform (cmd) chords always
    /// fall through to the OS / Emacs.
    ///
    /// Special read-only buffers (magit, *Help*, …) are skipped: they are
    /// already fully modal via their own keymap, which binds plain keys like
    /// `s` (stage) that evil-normal doesn't know about. Without this guard the
    /// evil intercept would swallow those keys before the special-buffer layer
    /// ever runs. Their keymap takes precedence over evil.
    fn key_evil_modal(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if !self.evil_intercepts() || self.active.special.is_some() || ks.modifiers.platform {
            return Handled::No;
        }
        if self.vim.op.is_some() {
            return self.key_operator_pending(ks, cx);
        }
        let chord = chord_string(ks);
        // Vim/Helix count prefix: at the start of a command, a digit is a
        // repeat count, not a command — `3j`, `2dd`, `5w`. `0` keeps its
        // binding (start of line) unless a count is already being typed, which
        // is exactly vim's rule. The count is consumed by the next binding that
        // resolves; Escape and an unbound key clear it (see below).
        if self.pending_keys.is_empty()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && let Some(d) = Self::ascii_digit(&chord)
            && (d != 0 || self.modal_count.is_some())
        {
            let n = self.modal_count.unwrap_or(0).saturating_mul(10) + d as usize;
            // Cap it: a pasted digit run shouldn't turn into a multi-million
            // iteration loop that wedges the UI.
            self.modal_count = Some(n.min(10_000));
            self.status = format!("{n}").into();
            cx.notify();
            cx.stop_propagation();
            return Handled::Yes;
        }
        let candidate = if self.pending_keys.is_empty() {
            chord.clone()
        } else {
            format!("{} {}", self.pending_keys.join(" "), chord)
        };
        // Every active mode's scoped keymap ("evil-normal:<mode>") shadows
        // the global Normal map, top of the stack first.
        let state = self.evil_keymap();
        if let Some(expr) = self
            .keymap
            .resolve_evil(state, &self.active.modes, &candidate)
            .map(str::to_string)
        {
            self.pending_keys.clear();
            self.status = SharedString::default();
            // Consume any count prefix (`3dd`, `5G`); see `dispatch_counted`.
            let count = self.modal_count.take();
            // A new Normal-state command: the previous one is done (and, if
            // it changed the buffer, becomes what `.` repeats).
            if self.evil == EvilState::Normal {
                self.dot_boundary(&expr);
                self.register_boundary(&expr);
            }
            // Visual keys keep `'<` / `'>` (and `gv`) current before they act.
            if matches!(
                self.evil,
                EvilState::Visual | EvilState::VisualLine | EvilState::VisualBlock
            ) {
                self.note_visual_exit();
            }
            // Jump commands (G, %, n, …) remember where they started.
            if self.evil_intercepts() && self.is_jump_expr(&expr) {
                self.record_jump();
            }
            // An operator (`d`) or a `%c` binding (`m`, `"`) waits for more
            // input instead of running now.
            if !self.evil_route_binding(&expr, &candidate, count, cx) {
                self.dispatch_counted(&expr, count, cx);
            }
            cx.stop_propagation();
            return Handled::Yes;
        }
        if self
            .keymap
            .is_prefix_evil(state, &self.active.modes, &candidate)
        {
            self.pending_keys.push(chord);
            // Keep the count visible while the chord completes (`3d-` → `3dd`).
            let count = self.modal_count.map(|n| n.to_string()).unwrap_or_default();
            self.status = format!("{count}{}-", pretty_sequence(&candidate)).into();
            cx.notify();
            cx.stop_propagation();
            return Handled::Yes;
        }
        // No evil binding/prefix for this sequence. A plain (non-Ctrl/Alt) key
        // is evil-owned: swallow it as a no-op — unless it's completing an
        // Emacs prefix already pending (then let the Emacs dispatch finish it).
        // Ctrl/Alt chords always fall through so unshadowed Emacs keys work.
        if !ks.modifiers.control && !ks.modifiers.alt {
            let continues_emacs = !self.pending_keys.is_empty()
                && (self
                    .keymap
                    .resolve(&self.active.modes, &candidate)
                    .is_some()
                    || self.keymap.is_prefix(&self.active.modes, &candidate));
            if !continues_emacs {
                self.pending_keys.clear();
                // An unbound key aborts the whole command, count included (vim
                // beeps and forgets); leaving it set would silently multiply the
                // NEXT command the user types.
                self.modal_count = None;
                self.status = SharedString::default();
                cx.notify();
                cx.stop_propagation();
                return Handled::Yes;
            }
        }
        // Fall through to the Emacs dispatch with `pending_keys` intact.
        Handled::No
    }

    /// Modal leader chords where the `evil-normal` keymap never reaches:
    /// special buffers (magit, dashboards, terminals — skipped by
    /// [`key_evil_modal`](Self::key_evil_modal) so their own keymaps win) and
    /// Insert state. Resolves against the `<style>-normal:<major>` overlay
    /// first (so per-mode leader bindings shadow global ones), then the
    /// [`LEADER_KEYMAP`](crate::mode::LEADER_KEYMAP) that `evil-leader-set`
    /// fills. A plain key never STARTS a sequence in Insert state or a live
    /// terminal — it types — so there only the Ctrl/Alt alt-leader (`M-SPC`)
    /// opens one. Anything neither map knows falls through untouched, except
    /// the dead end of a leader sequence, which is swallowed (not typed).
    fn key_leader(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        let special = self.active.special.is_some();
        let insert = self.evil == EvilState::Insert;
        if self.evil == EvilState::Disabled || ks.modifiers.platform || !(special || insert) {
            return Handled::No;
        }
        let chord = chord_string(ks);
        let plain = !ks.modifiers.control && !ks.modifiers.alt;
        let typing = insert || self.active_running_terminal_id().is_some() || self.grid_editing();
        if self.pending_keys.is_empty() && plain && typing {
            return Handled::No;
        }
        let pending = self.pending_keys.join(" ");
        let sequence = if pending.is_empty() {
            chord.clone()
        } else {
            format!("{pending} {chord}")
        };
        let overlay: Option<String> = special
            .then(|| {
                self.active
                    .modes
                    .names()
                    .last()
                    .map(|m| format!("{}:{m}", self.modal_collection_prefix()))
            })
            .flatten();
        match self.keymap.resolve_leader(overlay.as_deref(), &sequence) {
            LeaderMatch::Bound(expr) => {
                let expr = expr.to_string();
                self.pending_keys.clear();
                self.status = SharedString::default();
                self.dispatch_recorded(&expr, cx);
            }
            LeaderMatch::Prefix => {
                self.pending_keys.push(chord);
                self.status = format!("{}-", pretty_sequence(&sequence)).into();
                cx.notify();
            }
            LeaderMatch::Miss => {
                // Only claim the dead end of a sequence the leader map started;
                // anything else (an Emacs `C-x …` in progress, a plain key the
                // buffer's own keymap binds) belongs to the later layers.
                if pending.is_empty() || !self.keymap.is_prefix_mode(LEADER_KEYMAP, &pending) {
                    return Handled::No;
                }
                self.pending_keys.clear();
                self.status = format!("{} is undefined", pretty_sequence(&sequence)).into();
                cx.notify();
            }
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// Evil Insert: a chord bound in `evil-insert` (e.g. Escape → normal) wins;
    /// otherwise fall through (plain keys self-insert, C-x etc. still work).
    fn key_evil_insert(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.evil == EvilState::Insert
            && self.pending_keys.is_empty()
            && let Some(expr) = self
                .keymap
                .resolve_mode(self.evil_insert_keymap(), &chord_string(ks))
                .map(str::to_string)
        {
            // `C-r a` (insert register a): wait for the register key.
            if !self.evil_route_binding(&expr, &chord_string(ks), None, cx) {
                self.dispatch_recorded(&expr, cx);
            }
            cx.stop_propagation();
            return Handled::Yes;
        }
        Handled::No
    }

    /// Under evil, a special buffer may bind a Ctrl/Alt chord in its
    /// `evil-normal:<major>` overlay (e.g. `C-d`/`C-u` half-page scroll in a
    /// *compilation* window). Consult that overlay FIRST for a lone chord; an
    /// unbound one falls through to the normal dispatch, so C-x C-c, C-g, and
    /// any ctrl-bound mode keys still work. Additive: nothing binds ctrl chords
    /// here unless the evil layer opted in.
    fn key_special_chord_overlay(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.active.special.is_some()
            && self.evil_intercepts()
            && (ks.modifiers.control || ks.modifiers.alt)
            && !ks.modifiers.platform
            && self.pending_keys.is_empty()
            && let Some(km) = self
                .active
                .modes
                .names()
                .last()
                .map(|m| format!("{}:{m}", self.modal_collection_prefix()))
            && let Some(expr) = self
                .keymap
                .resolve_mode(&km, &chord_string(ks))
                .map(str::to_string)
        {
            self.dispatch_recorded(&expr, cx);
            cx.stop_propagation();
            return Handled::Yes;
        }
        Handled::No
    }

    /// Special read-only buffers (magit-style): every plain key is a command
    /// resolved against the buffer's keymap — never self-insert. Ctrl/Alt
    /// chords fall through to the normal dispatch (so C-x C-c, C-g, and any
    /// ctrl-bound mode keys still work). Mirrors Evil Normal.
    fn key_special_buffer(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.active.special.is_none()
            || ks.modifiers.control
            || ks.modifiers.alt
            || ks.modifiers.platform
        {
            return Handled::No;
        }
        // Remote Special buffers keep cursor movement and `q` (quit local view)
        // local, and forward domain action keys directly to the host.
        if self.active.remote.is_some() {
            let chord = chord_string(ks);
            let local_cmd = match chord.as_str() {
                "j" | "n" | "down" => Some(EditorCommand::NextLine),
                "k" | "p" | "up" => Some(EditorCommand::PreviousLine),
                "left" => Some(EditorCommand::BackwardChar),
                "right" => Some(EditorCommand::ForwardChar),
                "home" => Some(EditorCommand::BeginningOfLine),
                "end" => Some(EditorCommand::EndOfLine),
                "pagedown" => Some(EditorCommand::ScrollUp),
                "pageup" => Some(EditorCommand::ScrollDown),
                "q" => Some(EditorCommand::KillBuffer),
                _ => None,
            };
            if let Some(cmd) = local_cmd {
                self.pending_keys.clear();
                self.apply_command(cmd, cx);
                cx.stop_propagation();
                return Handled::Yes;
            }
            if self.multiplexer_client_handle_special_key(&chord) {
                cx.stop_propagation();
                return Handled::Yes;
            }
        }
        self.pending_keys.push(chord_string(ks));
        let sequence = self.pending_keys.join(" ");
        // Emacs keybindings are the default: plain (non-modal) editing
        // resolves straight against the buffer's own keymap, untouched. Under
        // evil-mode or helix-mode ONLY, a `<style>-normal:<major>` keymap is
        // consulted FIRST (see `modal_collection_prefix`), so the Scheme modal
        // layer (`evil-collection-init` / `helix-collection-init`) can overlay
        // vim/helix keys on these read-only buffers — magit, dired, … —
        // without disturbing their Emacs-default keymaps. The overlay is pure
        // policy in Scheme; this is only the mechanism. Inert when modal off.
        let scoped: Option<String> = self
            .evil_intercepts()
            .then(|| {
                self.active
                    .modes
                    .names()
                    .last()
                    .map(|m| format!("{}:{m}", self.modal_collection_prefix()))
            })
            .flatten();
        if let Some(expr) = scoped
            .as_deref()
            .and_then(|m| self.keymap.resolve_mode(m, &sequence))
            .map(str::to_string)
        {
            self.pending_keys.clear();
            self.status = SharedString::default();
            self.dispatch_recorded(&expr, cx);
        } else if scoped
            .as_deref()
            .is_some_and(|m| self.keymap.is_prefix_mode(m, &sequence))
        {
            // The evil overlay has a LONGER binding for this sequence (e.g.
            // `g g` / `g r` in magit). Pend for the next key even though the
            // base keymap may bind this exact key on its own (single `g` =
            // refresh). This is how evil-collection turns `g` into a prefix
            // in magit without disturbing the Emacs-default keymap beneath —
            // checked before the base exact-match below so the prefix wins.
            self.status = format!("{}-", pretty_sequence(&sequence)).into();
            cx.notify();
        } else if let Some(expr) = self
            .keymap
            .resolve(&self.active.modes, &sequence)
            .map(str::to_string)
        {
            self.pending_keys.clear();
            self.status = SharedString::default();
            self.dispatch_recorded(&expr, cx);
        } else if self.keymap.is_prefix(&self.active.modes, &sequence) {
            self.status = format!("{}-", pretty_sequence(&sequence)).into();
            cx.notify();
        } else {
            self.pending_keys.clear();
            cx.notify();
        }
        cx.stop_propagation();
        Handled::Yes
    }

    /// Emacs universal-argument: `C-u` and `M-<digit>` begin a numeric prefix
    /// that the next command consumes as a repeat count. While the argument
    /// is being read, digits (and further `C-u`) are swallowed here; any
    /// other key ends the argument and falls through to run as the command.
    fn key_universal_argument(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> Handled {
        if self.handle_prefix_arg(ks, cx) {
            cx.stop_propagation();
            return Handled::Yes;
        }
        Handled::No
    }

    /// The final catch-all: platform (cmd) chords, then ordinary Emacs prefix
    /// sequences resolved against the mode keymaps. Plain printable keys are
    /// left to the IME (self-insert) and OS-special keys to the GPUI actions.
    fn key_emacs(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let is_text = ks.key_char.is_some()
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.platform;

        // Platform (cmd) chords: dispatch when bound (e.g. cmd-c/x/v), otherwise
        // fall through to the OS WITHOUT consuming the event, so system shortcuts
        // (cmd-q, cmd-w, cmd-m, cmd-h, …) still work. No multi-key cmd sequences.
        if self.pending_keys.is_empty() && ks.modifiers.platform {
            let chord = chord_string(ks);
            if let Some(expr) = self
                .keymap
                .resolve(&self.active.modes, &chord)
                .map(str::to_string)
            {
                self.dispatch_recorded(&expr, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.pending_keys.is_empty() {
            if is_text {
                return; // self-insert via the IME
            }
            if !(ks.modifiers.control || ks.modifiers.alt) {
                return; // OS-special key; handled as a GPUI action
            }
        }

        self.pending_keys.push(chord_string(ks));
        let sequence = self.pending_keys.join(" ");

        if let Some(expr) = self
            .keymap
            .resolve(&self.active.modes, &sequence)
            .map(str::to_string)
        {
            self.pending_keys.clear();
            self.status = SharedString::default(); // clear any prefix echo
            self.dispatch_recorded(&expr, cx);
        } else if self.keymap.is_prefix(&self.active.modes, &sequence) {
            self.status = format!("{}-", pretty_sequence(&sequence)).into();
            cx.notify();
        } else {
            self.status = format!("{} is undefined", pretty_sequence(&sequence)).into();
            self.pending_keys.clear();
            cx.notify();
        }
        cx.stop_propagation();
    }

    // --- GPUI action handlers (OS-special keys -> commands) ----------------
    //
    // Backspace/Delete/Enter/Tab/arrows/Home/End are bound as gpui actions,
    // which dispatch before `on_key_down` — so none of them reach
    // `dispatch_keystroke`'s layers. [`Self::route_action_key`] is their
    // equivalent: ONE precedence order shared by every such key (mirroring
    // `dispatch_keystroke`: modal surfaces, then grid, terminal, special
    // buffer, ghost, modal keymap). Each `act_*` handler only describes how its
    // key behaves in each surface ([`ActionKey`]) and supplies the plain-buffer
    // fallback for when no layer claimed it.

    /// Route an OS-special key through the shared layers. True when a layer
    /// handled (or deliberately swallowed) it; false means "run the fallback".
    pub(super) fn route_action_key(&mut self, k: &ActionKey, cx: &mut Context<Self>) -> bool {
        if self.read_key_action(k.name, cx) {
            return true;
        }
        if self.context_menu_open() {
            match k.name {
                "up" => self.context_menu_move(-1, cx),
                "down" => self.context_menu_move(1, cx),
                "enter" => self.context_menu_select_current(cx),
                _ => self.context_menu_close(cx),
            }
            return true;
        }
        if self.titlebar_dropdown_open() {
            (k.titlebar)(self, cx);
            return true;
        }
        if self.transient.is_some() {
            return true; // transient is modal; unbound keys are ignored
        }
        if self.vim.sub_confirm.is_some() {
            return true; // `:s///c` is modal; action keys must not mutate the buffer
        }
        if self.helm.is_some() {
            // Helm is modal: a key with no Helm meaning must still not edit or
            // move in the buffer underneath.
            if let Some(f) = k.helm {
                f(self, cx);
            }
            return true;
        }
        // The key completes a pending prefix (`C-c <left>`, `C-w <left>`):
        // route it like any other keystroke so the sequence resolves.
        if !self.pending_keys.is_empty()
            && self.minibuffer.is_none()
            && let Ok(ks) = Keystroke::parse(k.name)
        {
            self.dispatch_keystroke(&ks, cx);
            return true;
        }
        match &k.popup {
            PopupKey::Ignore => {}
            PopupKey::Dismiss => self.completion_popup = None,
            PopupKey::Run(cmd) => {
                if self.popup_special_key(k.name, cmd(), cx) {
                    return true;
                }
            }
        }
        if self.minibuffer.is_some() {
            (k.minibuffer)(self, cx);
            return true;
        }
        // grid: cell editor or grid keymap
        self.grid_action_key(k.name, cx)
            // hex buffer: its keymap (an unbound key is swallowed)
            || self.hex_action_key(k.name, cx)
            // terminal: sent to the shell, like every plain key in a terminal
            // (before the modal keymap, matching `dispatch_keystroke`)
            || self.terminal_action_key(k.name, cx)
            // read-only buffer: the key is consumed whether or not it's bound
            || (k.special && self.special_key(k.name, cx))
            // a visible ghost suggestion's `ghost`-keymap binding (after the
            // popup and the modal surfaces, so a suggestion left showing behind
            // an open minibuffer can't steal its key)
            || (k.ghost && self.ghost_special_key(k.name, cx))
            // an evil/helix keymap binding for this key wins over the default
            || self.modal_action_key(k.name, cx)
    }

    pub(super) fn act_backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.route_action_key(&KEY_BACKSPACE, cx) {
            return;
        }
        if self.evil_intercepts() {
            self.apply_command(EditorCommand::BackwardChar, cx); // vim: move left
        } else {
            self.record_event(MacroEvent::Command("(delete-backward-char)".into()));
            self.apply_command(EditorCommand::DeleteBackwardChar, cx);
            if self.completion_popup.is_some() {
                self.popup_refilter(cx);
            }
        }
    }
    pub(super) fn act_delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        if self.route_action_key(&KEY_DELETE, cx) {
            return;
        }
        // No `evil_intercepts` branch on purpose: in vim, Del in Normal mode
        // deletes the char under the cursor (like `x`), unlike Backspace which
        // only moves left — see act_backspace.
        if !self.evil_intercepts() {
            self.record_event(MacroEvent::Command("(delete-char)".into()));
        }
        self.apply_command(EditorCommand::DeleteChar, cx);
    }
    pub(super) fn act_left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_LEFT, cx) {
            self.apply_command(EditorCommand::BackwardChar, cx);
        }
    }
    pub(super) fn act_right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_RIGHT, cx) {
            self.apply_command(EditorCommand::ForwardChar, cx);
        }
    }
    pub(super) fn act_up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_UP, cx) {
            self.apply_command(EditorCommand::PreviousLine, cx);
        }
    }
    pub(super) fn act_down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_DOWN, cx) {
            self.apply_command(EditorCommand::NextLine, cx);
        }
    }
    pub(super) fn act_home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_HOME, cx) {
            self.apply_command(EditorCommand::BeginningOfLine, cx);
        }
    }
    pub(super) fn act_end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        if !self.route_action_key(&KEY_END, cx) {
            self.apply_command(EditorCommand::EndOfLine, cx);
        }
    }
    pub(super) fn act_newline(&mut self, _: &Newline, _: &mut Window, cx: &mut Context<Self>) {
        if self.route_action_key(&KEY_ENTER, cx) {
            return;
        }
        if !self.evil_intercepts() && !self.mode_key("enter", cx) {
            // a mode may rebind RET (comint send-input); else insert a newline
            self.record_event(MacroEvent::Command("(newline)".into()));
            self.apply_command(EditorCommand::Newline, cx);
        }
    }
    pub(super) fn act_tab(&mut self, _: &Tab, _: &mut Window, cx: &mut Context<Self>) {
        // A modal user's explicit TAB binding is consulted (last) by the
        // router, so it isn't shadowed by a mode map like org-tab.
        if self.route_action_key(&KEY_TAB, cx) {
            return;
        }
        if !self.mode_key("tab", cx) {
            // A mode binding (e.g. org-mode's `org-tab` heading cycle) wins in
            // every state, including evil Normal/Visual — TAB is a gpui action
            // key that never reaches the evil keymap, so consult the mode map
            // here or modal users lose it. The plain indent fallback still only
            // runs when evil isn't intercepting; in evil Normal, TAB is Vim's
            // C-i (jump forward) — the same key on a terminal.
            if !self.evil_intercepts() {
                self.record_event(MacroEvent::Command("(indent-for-tab-command)".into()));
                self.apply_command(EditorCommand::IndentForTab, cx);
            } else if self.evil == EvilState::Normal
                && !self.modal_helix
                && self.active.special.is_none()
            {
                self.evil_jump(true, cx);
            }
        }
    }
    pub(super) fn act_select_left(
        &mut self,
        _: &SelectLeft,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.minibuffer.is_none() && !self.titlebar_dropdown_open() {
            if self.grid_action_key("shift-left", cx) {
                return;
            }
            self.apply_command(EditorCommand::ExtendBackwardChar, cx);
        }
    }
    pub(super) fn act_select_right(
        &mut self,
        _: &SelectRight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.minibuffer.is_none() && !self.titlebar_dropdown_open() {
            if self.grid_action_key("shift-right", cx) {
                return;
            }
            self.apply_command(EditorCommand::ExtendForwardChar, cx);
        }
    }
    pub(super) fn act_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.minibuffer.is_none() && !self.titlebar_dropdown_open() {
            self.apply_command(EditorCommand::MarkWholeBuffer, cx);
        }
    }
}

/// How one OS-special (gpui action) key behaves in each modal surface; see
/// [`Editor::route_action_key`].
pub(super) struct ActionKey {
    /// The key's name in keymaps and the PTY encoder ("backspace", "up", …).
    pub(super) name: &'static str,
    /// While the title-bar dropdown is open.
    titlebar: fn(&mut Editor, &mut Context<Editor>),
    /// While Helm is open; `None` swallows the key.
    helm: Option<fn(&mut Editor, &mut Context<Editor>)>,
    /// While the completion popup is open.
    popup: PopupKey,
    /// While the minibuffer is open.
    minibuffer: fn(&mut Editor, &mut Context<Editor>),
    /// Consult (and be consumed by) a special buffer's keymap. Off for motion
    /// keys, which must keep moving point in read-only buffers.
    special: bool,
    /// Consult the `ghost` keymap while a suggestion is visible.
    ghost: bool,
}

/// What an action key does while the completion popup is open.
pub(super) enum PopupKey {
    /// Nothing: fall through to the next layer.
    Ignore,
    /// Close the popup, then fall through.
    Dismiss,
    /// The `completion`-keymap binding, or this default command if unbound.
    Run(fn() -> EditorCommand),
}

pub(super) const KEY_BACKSPACE: ActionKey = ActionKey {
    name: "backspace",
    titlebar: |e, cx| e.titlebar_dropdown_backspace(cx),
    helm: Some(|e, cx| e.helm_backspace(cx)),
    popup: PopupKey::Ignore,
    minibuffer: |e, cx| e.mb_backspace(cx),
    special: true,
    ghost: false,
};
pub(super) const KEY_DELETE: ActionKey = ActionKey {
    name: "delete",
    titlebar: |e, cx| e.titlebar_dropdown_delete(cx),
    helm: None, // Helm's input has no forward-delete
    popup: PopupKey::Ignore,
    minibuffer: |e, cx| e.mb_delete(cx),
    special: true,
    ghost: false,
};
pub(super) const KEY_LEFT: ActionKey = ActionKey {
    name: "left",
    titlebar: |e, cx| e.titlebar_dropdown_cursor_move(-1, cx),
    helm: None,
    popup: PopupKey::Dismiss, // horizontal motion dismisses the popup
    minibuffer: |e, cx| e.mb_left(cx),
    special: false,
    ghost: false,
};
pub(super) const KEY_RIGHT: ActionKey = ActionKey {
    name: "right",
    titlebar: |e, cx| e.titlebar_dropdown_cursor_move(1, cx),
    helm: None,
    popup: PopupKey::Dismiss, // horizontal motion dismisses the popup
    minibuffer: |e, cx| e.mb_right(cx),
    special: false,
    ghost: false,
};
pub(super) const KEY_UP: ActionKey = ActionKey {
    name: "up",
    titlebar: |e, cx| e.titlebar_dropdown_move(-1, cx),
    helm: Some(|e, cx| e.helm_previous(cx)),
    popup: PopupKey::Run(|| EditorCommand::CompletionPrevious),
    minibuffer: |e, cx| e.mb_history(-1, cx), // older
    special: false,
    ghost: false,
};
pub(super) const KEY_DOWN: ActionKey = ActionKey {
    name: "down",
    titlebar: |e, cx| e.titlebar_dropdown_move(1, cx),
    helm: Some(|e, cx| e.helm_next(cx)),
    popup: PopupKey::Run(|| EditorCommand::CompletionNext),
    minibuffer: |e, cx| e.mb_history(1, cx), // newer
    special: false,
    ghost: false,
};
pub(super) const KEY_HOME: ActionKey = ActionKey {
    name: "home",
    titlebar: |e, cx| e.titlebar_dropdown_cursor_set(0, cx),
    helm: None,
    popup: PopupKey::Ignore,
    minibuffer: |e, cx| e.mb_move(0, cx),
    special: false,
    ghost: false,
};
pub(super) const KEY_END: ActionKey = ActionKey {
    name: "end",
    titlebar: |e, cx| e.titlebar_dropdown_cursor_set(usize::MAX, cx),
    helm: None,
    popup: PopupKey::Ignore,
    minibuffer: |e, cx| {
        let len = e.minibuffer.as_ref().map_or(0, |mb| mb.input.len());
        e.mb_move(len, cx);
    },
    special: false,
    ghost: false,
};
pub(super) const KEY_ENTER: ActionKey = ActionKey {
    name: "enter",
    titlebar: |e, cx| e.titlebar_dropdown_select_current(cx),
    helm: Some(|e, cx| e.helm_accept(cx)),
    popup: PopupKey::Run(|| EditorCommand::CompletionAccept),
    minibuffer: |e, cx| e.mb_submit(cx),
    special: true, // RET runs its binding (e.g. visit/expand)
    ghost: true,   // some setups accept a suggestion on RET
};
pub(super) const KEY_TAB: ActionKey = ActionKey {
    name: "tab",
    titlebar: |_, _| {}, // dropdown is modal; TAB has no filter binding
    // complete to selection / descend folders
    helm: Some(|e, cx| e.helm_complete(cx)),
    popup: PopupKey::Run(|| EditorCommand::CompletionNext),
    minibuffer: |e, cx| e.mb_complete(cx),
    special: true, // TAB runs its binding (e.g. toggle section)
    // scheme/ghost.scm binds TAB to ghost-text-accept. Before the
    // modal and mode maps, so e.g. org-tab doesn't shadow an accept.
    ghost: true,
};

/// The cmd-c/x/v keystroke a PC clipboard chord stands for, or `None` when `ks`
/// isn't one. cmd is the Win key on Windows (and Super on Linux), where the OS
/// keeps Win+C/X/V for itself, so these are the only clipboard keys there:
///
/// - `ctrl-insert` copy, `shift-insert` paste, `shift-delete` cut — the CUA
///   keys Emacs binds on every platform, so they alias on macOS too.
/// - `ctrl-shift-c` copy, `ctrl-shift-v` paste — the terminal-emulator
///   convention (Windows Terminal, GNOME Terminal, …), off macOS only: there
///   cmd-c/v already work and a terminal user may want C-S-c sent to the shell.
fn clipboard_alias(ks: &Keystroke, mac: bool) -> Option<Keystroke> {
    let m = &ks.modifiers;
    if m.platform || m.alt || m.function {
        return None;
    }
    let key = ks.key.to_ascii_lowercase();
    let target = match (m.control, m.shift, key.as_str()) {
        (true, false, "insert") => "c",
        (false, true, "insert") => "v",
        (false, true, "delete") => "x",
        (true, true, "c") if !mac => "c",
        (true, true, "v") if !mac => "v",
        _ => return None,
    };
    Keystroke::parse(&format!("cmd-{target}")).ok()
}

/// The `cmd-=` / `cmd--` / `cmd-0` zoom keystroke a platform zoom chord stands
/// for, or `None` when `ks` isn't one:
///
/// - On **every OS**, `shift-cmd-=` / `shift-cmd-+` (pressing `Cmd++` on a US
///   keyboard where `+` is `Shift+=`) aliases to `cmd-=`.
/// - On **Windows & Linux**, `ctrl-=`, `ctrl-+`, `ctrl-shift-=`,
///   `ctrl-shift-+` alias to `cmd-=`, `ctrl--` to `cmd--`, and `ctrl-0` to
///   `cmd-0`, matching standard OS shortcuts across buffers, modal states,
///   terminals, and grids.
fn zoom_alias(ks: &Keystroke, mac: bool) -> Option<Keystroke> {
    let m = &ks.modifiers;
    if m.alt || m.function {
        return None;
    }
    let target = if m.platform && !m.control && m.shift && matches!(ks.key.as_str(), "=" | "+") {
        "="
    } else if !mac && m.control && !m.platform {
        match (m.shift, ks.key.as_str()) {
            (_, "=" | "+") => "=",
            (false, "-") => "-",
            (false, "0") => "0",
            _ => return None,
        }
    } else {
        return None;
    };
    Keystroke::parse(&format!("cmd-{target}")).ok()
}

/// Whether a keystroke in a live terminal belongs to the editor instead of the
/// shell: an in-progress editor sequence continues, `C-x` is the editor prefix,
/// platform (cmd) chords stay the editor's (so cmd-c/cmd-v copy/paste and cmd-q
/// work), a chord listed in the whitespace-separated `passthrough` option is
/// the user's escape hatch, and a Ctrl/Alt chord that opens a leader sequence
/// (the alt leader) is handed over. A plain key always types into the shell.
fn terminal_key_goes_to_editor(
    ks: &Keystroke,
    pending: bool,
    passthrough: &str,
    keymap: &crate::mode::Keymap,
) -> bool {
    if pending || ks.modifiers.platform || (ks.modifiers.control && ks.key == "x") {
        return true;
    }
    let chord = chord_string(ks);
    if passthrough.split_whitespace().any(|k| k == chord) {
        return true;
    }
    (ks.modifiers.control || ks.modifiers.alt) && keymap.is_prefix_mode(LEADER_KEYMAP, &chord)
}

#[cfg(test)]
mod tests {
    use super::{clipboard_alias, terminal_key_goes_to_editor, zoom_alias};
    use crate::mode::{Keymap, LEADER_KEYMAP};
    use gpui::Keystroke;

    fn key(s: &str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn terminal_routes_only_editor_chords_away_from_the_shell() {
        let mut km = Keymap::default();
        km.define(LEADER_KEYMAP, "space n o", "delete-other-windows");
        km.define(LEADER_KEYMAP, "alt-space n o", "delete-other-windows");
        let to_editor = |k: &str, pending: bool, pass: &str| {
            terminal_key_goes_to_editor(&key(k), pending, pass, &km)
        };

        // The shell owns ordinary keys — including the plain leader (SPC types)
        // and job control (Ctrl+Z / SIGTSTP).
        assert!(!to_editor("space", false, ""));
        assert!(!to_editor("ctrl-c", false, ""));
        assert!(!to_editor("ctrl-z", false, ""));
        assert!(!to_editor("alt-o", false, ""));
        // Built-in editor chords.
        assert!(to_editor("ctrl-x", false, ""));
        assert!(to_editor("cmd-v", false, ""));
        // An in-progress sequence keeps going to the editor.
        assert!(to_editor("n", true, ""));
        // The alt leader opens a leader sequence.
        assert!(to_editor("alt-space", false, ""));
        // User pass-through list.
        assert!(to_editor("alt-o", false, "ctrl-] alt-o"));
        assert!(!to_editor("alt-p", false, "ctrl-] alt-o"));
        // Default pass-through list hands M-x and M-: to the editor while
        // keeping ordinary shell keys in the terminal.
        let default_pass = crate::settings::Settings::default();
        let default_pass = default_pass.terminal_passthrough_keys();
        assert!(to_editor("alt-x", false, default_pass));
        assert!(to_editor("alt-:", false, default_pass));
        assert!(!to_editor("ctrl-c", false, default_pass));
        assert!(!to_editor("ctrl-z", false, default_pass));
        assert!(!to_editor("alt-o", false, default_pass));
    }

    #[test]
    fn pc_clipboard_chords_alias_to_cmd() {
        let alias =
            |k: &str, mac: bool| clipboard_alias(&key(k), mac).map(|ks| super::chord_string(&ks));
        for mac in [false, true] {
            assert_eq!(alias("ctrl-insert", mac).as_deref(), Some("cmd-c"));
            assert_eq!(alias("shift-insert", mac).as_deref(), Some("cmd-v"));
            assert_eq!(alias("shift-delete", mac).as_deref(), Some("cmd-x"));
        }
        // The terminal-emulator chords only where cmd isn't a usable modifier.
        assert_eq!(alias("ctrl-shift-c", false).as_deref(), Some("cmd-c"));
        assert_eq!(alias("ctrl-shift-v", false).as_deref(), Some("cmd-v"));
        assert_eq!(alias("ctrl-shift-c", true), None);
        assert_eq!(alias("ctrl-shift-v", true), None);
        // Everything else is left alone — Emacs's C-c / C-v / plain Delete.
        for k in [
            "ctrl-c",
            "ctrl-v",
            "ctrl-x",
            "delete",
            "insert",
            "ctrl-alt-insert",
        ] {
            assert_eq!(alias(k, false), None, "{k}");
        }
        // An aliased chord routes to the editor in a live terminal, like cmd-v.
        let km = Keymap::default();
        let v = clipboard_alias(&key("ctrl-shift-v"), false).unwrap();
        assert!(terminal_key_goes_to_editor(&v, false, "", &km));
    }

    #[test]
    fn platform_zoom_chords_alias_to_cmd() {
        let alias =
            |k: &str, mac: bool| zoom_alias(&key(k), mac).map(|ks| super::chord_string(&ks));
        // Windows & Linux: standard Ctrl+= / Ctrl++ / Ctrl-- / Ctrl-0 zoom.
        for k in ["ctrl-=", "ctrl-+", "ctrl-shift-=", "ctrl-shift-+"] {
            assert_eq!(alias(k, false).as_deref(), Some("cmd-="), "{k}");
        }
        assert_eq!(alias("ctrl--", false).as_deref(), Some("cmd--"));
        assert_eq!(alias("ctrl-0", false).as_deref(), Some("cmd-0"));
        // Shift-Cmd-=/+ aliases to cmd-= on every OS.
        for mac in [false, true] {
            assert_eq!(alias("shift-cmd-=", mac).as_deref(), Some("cmd-="));
            assert_eq!(alias("shift-cmd-+", mac).as_deref(), Some("cmd-="));
        }
        // macOS: Ctrl-= stays free for Emacs expand-region.
        for k in ["ctrl-=", "ctrl-+", "ctrl--", "ctrl-0", "cmd-=", "cmd--"] {
            assert_eq!(alias(k, true), None, "mac should leave {k} unaliased");
        }
        // Alt-modified chords (e.g. C-M-= for expand-region) are untouched.
        for mac in [false, true] {
            assert_eq!(alias("ctrl-alt-=", mac), None);
            assert_eq!(alias("ctrl-alt--", mac), None);
        }
        // An aliased zoom chord routes to the editor in a live terminal.
        let km = Keymap::default();
        let z = zoom_alias(&key("ctrl-="), false).unwrap();
        assert!(terminal_key_goes_to_editor(&z, false, "", &km));
    }
}
