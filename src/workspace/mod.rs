use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{App, Bounds, Context, Entity, Pixels, SharedString, Window, div, prelude::*, px};

use crate::editor::Editor;
use crate::theme::Theme;
use gpui::ColorExt;

mod chrome;
mod quit;
mod update;

pub(crate) use chrome::caption_buttons;
use chrome::*;
pub use quit::*;
use update::*;

/// Height of one Helm row (candidate or source header) at the panel's 13px text.
const HELM_ROW_HEIGHT: f32 = 21.;
/// Height of the Helm prompt + pattern row above the candidates.
const HELM_PROMPT_HEIGHT: f32 = 29.;

/// The echo-area row beneath the minibuffer/mode line: a full-width line that
/// wraps long messages (LSP diagnostics, completion hints) instead of clipping
/// them at the window edge, capped at a few lines so it can't swallow the
/// editor. The full history remains in `*Messages*`.
fn echo_row(text: SharedString, color: gpui::Hsla, bg: gpui::Hsla) -> gpui::Div {
    // gpui shapes each child with `shape_line`, which panics (aborting the app)
    // on an embedded newline. So instead of collapsing the message to one line,
    // split it into physical lines and give each its OWN row — multi-line
    // messages (e.g. `email-status`) stack vertically, and no child ever holds a
    // newline. Single-line messages (the common case) still render as one row.
    // `max_h` + `overflow_hidden` cap the growth at a few lines.
    let mut col = div()
        .w_full()
        .px(px(8.))
        .pt(px(1.))
        .pb(px(4.))
        .max_h(px(160.))
        .overflow_hidden()
        .bg(bg)
        .text_color(color)
        .text_size(px(13.))
        .flex()
        .flex_col();
    let cleaned = text.replace('\r', "");
    for line in cleaned.split('\n') {
        // An empty line needs a non-empty child, or the row collapses to zero
        // height and the blank-line spacing is lost.
        let line = if line.is_empty() { " " } else { line };
        col = col.child(div().child(SharedString::from(line.to_string())));
    }
    col
}

/// The theme colors the bottom-region renderers share. Resolved once per frame
/// in `render` and threaded into each helper so every region uses identical
/// colors (and we read the `Theme` global only once).
#[derive(Clone, Copy)]
struct Colors {
    background: gpui::Hsla,
    mode_line_bg: gpui::Hsla,
    mode_line_fg: gpui::Hsla,
    prompt_color: gpui::Hsla,
    cursor_color: gpui::Hsla,
    dim: gpui::Hsla,
}

/// The top-level frame: an editor filling the window above a status line. This
/// is the root view GPUI renders, analogous to an Emacs frame containing one
/// window and the mode line.
mod context_menu;
mod file_explorer;
mod menubar;
mod panels;
mod titlebar;

pub use file_explorer::FileExplorerCommand;

pub struct Workspace {
    editor: Entity<Editor>,
    /// Set by the launch-time update check; rendered as a pill on the right of
    /// the title bar that the user clicks to download, then restart.
    update_status: Option<UpdateStatus>,
    /// Whether the compact hamburger app menu (Windows/Linux default) is open.
    compact_menu_open: bool,
    /// Open top-level menu index for the Windows/Linux in-window app menu
    /// (active dropdown in classic mode, or expanded category flyout in compact mode).
    open_app_menu: Option<usize>,
    /// Open nested `Submenu` item index inside the currently open level-1 app menu.
    open_app_submenu: Option<usize>,
    /// Linux client decorations: the left button went down on the title bar
    /// and hasn't moved yet. The window move starts on the first drag motion
    /// rather than the press, since handing the pointer to the compositor
    /// swallows the release — and with it, double-click-to-maximize.
    title_drag_pending: std::rc::Rc<std::cell::Cell<bool>>,
    /// Test counter for macOS title-bar drag starts (`TestWindow::start_window_move`
    /// is unimplemented in headless GPUI tests).
    #[cfg(all(test, target_os = "macos"))]
    titlebar_drag_starts: std::rc::Rc<std::cell::Cell<usize>>,
    /// Last `(liquid-glass, dark)` state applied to this window's OS backdrop,
    /// so toggling it in Settings or switching dark/light themes updates the
    /// native backdrop live.
    last_glass: Option<(bool, bool)>,
    /// Window focus observer installed on first render so the title bar and
    /// outer border around the buffers repaint immediately on focus changes.
    window_activation_observer: Option<gpui::Subscription>,
    /// OS light/dark appearance observer installed on first render so System
    /// appearance mode switches themes live across all windows.
    window_appearance_observer: Option<gpui::Subscription>,
    /// Horizontal scroll handle for the title-bar buffer pill tabs strip.
    tabs_scroll_handle: gpui::ScrollHandle,
    /// Last active tab identity `(is_remote, host_label, tab_label)` used to
    /// auto-scroll the active buffer pill tab into view when switching buffers.
    last_active_tab: Option<(bool, SharedString, SharedString)>,
    /// Last painted window bounds of each title-bar tab pill (by index) so the
    /// tab hover popover anchors directly beneath the hovered tab even when the
    /// strip is horizontally scrolled.
    tab_pill_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// Last painted window bounds of the title-bar workspace/host ("Default")
    /// switcher pill, captured in tests to verify its width matches the tabs.
    #[cfg(test)]
    switcher_trigger_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Last painted window bounds of the title-bar `+` new-workspace button,
    /// used to distinguish releasing on `+` (keep menu open) vs. releasing on
    /// the backdrop outside `+` (dismiss menu) after a hold-click.
    new_tab_button_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Last painted window bounds of each selectable item in the `+` dropdown
    /// menu (by `selectable_index`), captured in tests for drag-release tests.
    #[cfg(test)]
    new_buffer_menu_item_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// True while left mouse is pressed on `+` waiting for the hold timer.
    new_tab_hold_pending: bool,
    /// Monotonic token cancelling stale `+` hold-click timers.
    new_tab_hold_seq: u64,
    /// Index of the title-bar tab whose hover popover is currently shown.
    hovered_tab_popover: Option<usize>,
    /// Whether the pointer is currently over the hovered tab pill itself.
    tab_pill_hovered: Option<usize>,
    /// Whether the pointer is currently over the tab hover popover card.
    tab_popover_hovered: bool,
    /// Monotonic token cancelling pending hover-dismiss timers when the pointer
    /// moves smoothly between a tab pill and its popover.
    tab_popover_seq: u64,
    /// Native docked GPUI file tree explorer sidebar.
    file_explorer: file_explorer::FileExplorerState,
    /// Deferred focus requests queued when explorer commands arrive without a
    /// `&mut Window` handle (resolved on the very next `render`).
    pending_focus_explorer: bool,
    pending_focus_editor: bool,
    /// Last observed `file-explorer-show-hidden` setting value so toggling it
    /// in Settings refreshes an open explorer live.
    last_explorer_show_hidden: Option<bool>,
}

impl Workspace {
    pub fn new(editor: Entity<Editor>, cx: &mut Context<Self>) -> Self {
        // Re-render the frame (status/mode line, minibuffer) whenever the editor
        // changes, so it reflects status messages, mode state, and theme edits.
        cx.observe(&editor, |this, _, cx| {
            this.drain_file_explorer_commands(cx);
            this.sync_file_explorer_to_tab_group(cx);
            cx.notify();
        })
        .detach();
        crate::settings_window::register_editor(&editor, cx);
        let file_explorer = file_explorer::FileExplorerState::new(cx);
        Self {
            editor,
            update_status: None,
            compact_menu_open: false,
            open_app_menu: None,
            open_app_submenu: None,
            title_drag_pending: Default::default(),
            #[cfg(all(test, target_os = "macos"))]
            titlebar_drag_starts: Default::default(),
            last_glass: None,
            window_activation_observer: None,
            window_appearance_observer: None,
            tabs_scroll_handle: gpui::ScrollHandle::new(),
            last_active_tab: None,
            tab_pill_bounds: Rc::new(RefCell::new(HashMap::new())),
            #[cfg(test)]
            switcher_trigger_bounds: Rc::new(RefCell::new(None)),
            new_tab_button_bounds: Rc::new(RefCell::new(None)),
            #[cfg(test)]
            new_buffer_menu_item_bounds: Rc::new(RefCell::new(HashMap::new())),
            new_tab_hold_pending: false,
            new_tab_hold_seq: 0,
            hovered_tab_popover: None,
            tab_pill_hovered: None,
            tab_popover_hovered: false,
            tab_popover_seq: 0,
            file_explorer,
            pending_focus_explorer: false,
            pending_focus_editor: false,
            last_explorer_show_hidden: None,
        }
    }

    /// Log a status message to the editor's echo area and `*Messages*` buffer.
    /// Used by the launch-time update flow so its progress (checking, downloading)
    /// is visible in `*Messages*` like the interactive `check-for-updates` command.
    pub fn log_message(&self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.message(message, cx));
    }

    /// Move keyboard focus to the editor. Called once after the window opens.
    pub fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.editor.read(cx).focus_handle.clone();
        window.focus(&handle, cx);
    }

    /// If this workspace owns a buffer named `buffer_name`, switch to it (and
    /// clear its unread completion state) and return `true`.
    pub fn focus_buffer_by_name(&self, buffer_name: &str, cx: &mut Context<Self>) -> bool {
        self.editor.update(cx, |editor, cx| {
            editor.focus_notification_buffer(buffer_name, cx)
        })
    }

    /// Handle an `OSC 99` notification activation for `term_id` if owned by this workspace.
    /// Returns `Some(should_focus_window)` when this workspace owns `term_id`.
    pub fn handle_terminal_notification_response(
        &self,
        term_id: u64,
        notif_id: &str,
        button_index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        self.editor.update(cx, |editor, cx| {
            editor.on_terminal_notification_response(term_id, notif_id, button_index, cx)
        })
    }

    /// Run a Steel snippet against the editor synchronously (startup config:
    /// keymaps, theme, options must apply in order before the UI is driven).
    pub fn eval(&self, source: &str, cx: &mut Context<Self>) {
        let source = source.to_string();
        self.editor.update(cx, |editor, cx| {
            editor.run_script_blocking(&source, cx);
        });
    }

    /// The underlying [`Editor`] entity owned by this workspace window.
    pub fn editor(&self) -> Entity<Editor> {
        self.editor.clone()
    }

    /// Apply persisted GUI settings (`settings.json`) after bundled scripts and
    /// before the user's `init.scm`.
    pub fn apply_gui_settings(
        &self,
        gui: &crate::gui_settings::GuiSettings,
        system_is_dark: bool,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.apply_gui_settings(gui, system_is_dark, cx)
        });
    }

    /// Run the user's config (`init.scm`) like [`Self::eval`], but interrupt it
    /// after `timeout`, so an infinite loop in it can't hang startup.
    pub fn eval_user_config(
        &self,
        source: &str,
        timeout: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        let source = source.to_string();
        self.editor.update(cx, |editor, cx| {
            editor.run_script_blocking_within(&source, timeout, cx);
        });
    }

    /// Signal that startup config (bundled scripts + `init.scm`) is fully
    /// applied, so the editor stops swallowing plain keystrokes (which it does
    /// until now so a key pressed before `(evil-mode)` runs can't self-insert).
    pub fn mark_config_loaded(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.mark_config_loaded(cx));
    }

    /// Open files the OS handed us (see src/launch.rs) in this window.
    pub fn visit_files(&self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.visit_files(paths, cx));
    }

    /// Attach or pair to a remote multiplexer host (`macros --attach <url-or-pair-uri-or-alias>`),
    /// automatically entering remote-focused mode for that host.
    pub fn multiplexer_attach(&self, target: &str, cx: &mut Context<Self>) {
        let target = target.trim().to_string();
        self.editor.update(cx, |editor, cx| {
            editor.multiplexer_set_auto_focus_on_attach(true);
            if target.starts_with("macros+pair://") {
                editor.multiplexer_pair_and_connect(target, None, cx);
            } else {
                let norm = crate::multiplexer::client::normalize_base_url(&target).ok();
                let hosts = crate::multiplexer::config::load_hosts(
                    &crate::multiplexer::multiplexer_state_dir(),
                );
                if let Some(saved) = hosts
                    .into_iter()
                    .find(|h| h.alias == target || norm.as_deref() == Some(h.url.as_str()))
                {
                    let alias = saved.alias.clone();
                    editor.multiplexer_connect(
                        saved.alias,
                        saved.url,
                        saved.token,
                        saved.cert_fingerprint,
                        true,
                        cx,
                    );
                    if editor.multiplexer_has_connection(&alias) {
                        editor.multiplexer_set_focused_host(Some(alias), cx);
                    } else {
                        editor.multiplexer_set_auto_focus_on_attach(false);
                    }
                } else {
                    let alias = crate::multiplexer::client::default_alias_for_url(&target);
                    let focus_alias = alias.clone();
                    editor.multiplexer_connect(alias, target, None, None, true, cx);
                    if editor.multiplexer_has_connection(&focus_alias) {
                        editor.multiplexer_set_focused_host(Some(focus_alias), cx);
                    } else {
                        editor.multiplexer_set_auto_focus_on_attach(false);
                    }
                }
            }
        });
    }

    /// Open the files an edit-server client sent (`macros --client`).
    pub fn serve_client(&self, incoming: crate::server::Incoming, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.server_visit(incoming, cx));
    }

    /// Start the edit server if the `server` option (default on) asks for it.
    pub fn start_edit_server(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.reconcile_server(false, cx));
    }

    /// Apply `multiplexer-auto-start` and `multiplexer-auto-reconnect` on initial GUI launch.
    pub fn multiplexer_auto_startup(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.multiplexer_auto_startup(cx));
    }

    /// Run `after-init-hook` once startup + user config have loaded — where
    /// session restore (desktop / savehist, scheme/session.scm) runs.
    pub fn run_after_init(&self, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.run_after_init(cx));
    }

    /// Run the initial buffer's mode hooks, after the startup + user scripts have
    /// registered them (this is what brings up the Steel LSP for `*scratch*`),
    /// and push its `:init-value` minor modes (e.g. `set-abbrev-mode-default`).
    pub fn run_startup_hooks(&self, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.push_init_minors();
            editor.run_mode_hooks_once(cx);
            cx.notify();
        });
    }

    /// An OS window-close request: defer to the editor, which cancels the close
    /// and prompts to save when buffers are modified (see `Editor::confirm_quit`).
    pub fn confirm_quit(&self, cx: &mut Context<Self>) -> bool {
        self.editor.update(cx, |editor, cx| editor.confirm_quit(cx))
    }

    /// The OS close button on this window while other windows stay open and
    /// this one has unsaved buffers: prompt, then close only this window.
    fn confirm_close_window(&self, cx: &mut Context<Self>) -> bool {
        self.editor
            .update(cx, |editor, cx| editor.confirm_close_window(cx))
    }

    /// Whether any of this window's buffers have unsaved changes. Lets the
    /// window-close handler drop a clean secondary window outright while still
    /// routing a dirty one through the save prompt.
    pub fn has_unsaved_buffers(&self, cx: &App) -> bool {
        self.editor.read(cx).any_modified()
    }

    /// A request to close this window — the OS close button, or our own on
    /// Linux. Returns whether the window may close right now. Unsaved buffers
    /// get the same save/cancel prompt as C-x C-c. The last window closing
    /// quits the app (`confirm_quit` — prompting across every window, then
    /// `cx.quit()`). With another window still open, only this window closes:
    /// straight away when clean, or after the save/discard prompt when dirty —
    /// never quitting the app and discarding the other windows' edits.
    pub fn should_close_window(&self, cx: &mut Context<Self>) -> bool {
        if workspace_window_count(cx) <= 1 {
            return self.confirm_quit(cx);
        }
        if !self.has_unsaved_buffers(cx) {
            return true;
        }
        self.confirm_close_window(cx)
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.window_activation_observer.is_none() {
            self.window_activation_observer = Some(cx.observe_window_activation(
                window,
                |_workspace, _window, cx| {
                    cx.notify();
                },
            ));
        }
        if self.window_appearance_observer.is_none() {
            self.window_appearance_observer = Some(cx.observe_window_appearance(
                window,
                |workspace, window, cx| {
                    // Re-sync native backdrop dark/light polarity on the next
                    // frame after the OS theme changes (Windows DWM resets
                    // `DWMWA_USE_IMMERSIVE_DARK_MODE` to the OS theme after
                    // dispatching this callback).
                    workspace.last_glass = None;
                    crate::settings_window::sync_system_theme_all_windows(window.appearance(), cx);
                    cx.notify();
                },
            ));
        }
        if self.pending_focus_explorer {
            self.pending_focus_explorer = false;
            window.focus(&self.file_explorer.focus_handle, cx);
        } else if self.pending_focus_editor {
            self.pending_focus_editor = false;
            let focus = self.editor.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        }
        let show_hidden_setting = cx
            .global::<crate::settings::Settings>()
            .file_explorer_show_hidden();
        if self.last_explorer_show_hidden != Some(show_hidden_setting) {
            self.last_explorer_show_hidden = Some(show_hidden_setting);
            if self.file_explorer.open && self.file_explorer.show_hidden_override.is_none() {
                self.refresh_file_explorer(cx);
            }
        }
        let window_active = window.is_window_active();
        let settings = cx.global::<crate::settings::Settings>();
        let font = settings.font();
        let glass = settings.liquid_glass();
        let title_bar_opacity = settings.title_bar_opacity();
        let uses_backdrop = crate::glass::uses_window_backdrop(glass, title_bar_opacity);
        let buffer_bevel = settings.buffer_bevel();
        let menu_bar_style = settings.menu_bar_style();
        let theme = cx.global::<Theme>();
        let background = theme.background();
        let unfocused_title_bar_bg = theme.title_bar_bg();
        let active_title_bar_bg = theme.title_bar_bg_for_active(window_active);
        let backdrop_dark = crate::glass::is_dark(unfocused_title_bar_bg);
        if self.last_glass != Some((uses_backdrop, backdrop_dark)) {
            crate::glass::apply_window_background(window, uses_backdrop, backdrop_dark);
            self.last_glass = Some((uses_backdrop, backdrop_dark));
        }
        let raw_mode_line_bg = theme.color("mode-line-bg", background);
        let mode_line_bg = if raw_mode_line_bg == unfocused_title_bar_bg {
            active_title_bar_bg
        } else {
            raw_mode_line_bg
        };
        let colors = Colors {
            background,
            mode_line_bg,
            mode_line_fg: theme.color("mode-line-fg", theme.foreground()),
            prompt_color: theme.color("minibuffer-prompt", theme.foreground()),
            cursor_color: theme.color("cursor", theme.foreground()),
            dim: theme.color("dim", theme.foreground()),
        };

        // Pull the active bottom-region view (owned) before building it, so no
        // `&Editor` borrow is held across the `cx.listener` calls in the helpers.
        let transient = self.editor.read(cx).transient_view();
        let viewport_height = f32::from(window.viewport_size().height);
        let helm_lines =
            Self::helm_max_lines(viewport_height, cx.global::<crate::settings::Settings>());
        let helm = self.editor.read(cx).helm_view(helm_lines);
        let close_confirm = self.editor.read(cx).close_confirm_sheet_view();
        let minibuffer = self.editor.read(cx).minibuffer_view();
        let buffer_switcher_max_h = crate::editor::buffer_switcher_max_viewport_height(
            viewport_height,
            f32::from(TITLE_BAR_HEIGHT) - 2.0,
        );
        let buffer_switcher = self
            .editor
            .read(cx)
            .buffer_switcher_view(buffer_switcher_max_h);
        let new_buffer_menu = self.editor.read(cx).new_buffer_menu_view(cx);
        let titlebar_tabs = self.editor.read(cx).titlebar_tabs();
        if let Some((active_idx, active_tab)) =
            titlebar_tabs.iter().enumerate().find(|(_, tab)| tab.active)
        {
            let key = (
                buffer_switcher.trigger_remote,
                buffer_switcher.trigger_label.clone(),
                active_tab.label.clone(),
            );
            if self.last_active_tab.as_ref() != Some(&key) {
                self.last_active_tab = Some(key);
                self.tabs_scroll_handle.scroll_to_item(active_idx);
            }
        } else {
            self.last_active_tab = None;
        }
        let context_menu = self.editor.read(cx).context_menu_view();

        // The bottom region is, in priority order: a transient popup, the Helm
        // selection panel, the minibuffer, or the status / mode line (absent
        // when `mode-line` is off and nothing is in the echo area).
        let is_floating_modal = Self::floats_modal_over_editor(glass, buffer_bevel)
            && (transient.is_some() || helm.is_some());
        let bottom = if let Some(transient) = transient {
            Some(self.render_transient(transient, colors, window_active, cx))
        } else if let Some(helm) = helm {
            Some(self.render_helm(helm, viewport_height, colors, window_active, cx))
        } else if close_confirm.is_none()
            && let Some(mb) = minibuffer
        {
            Some(self.render_minibuffer(mb, colors, cx))
        } else {
            self.render_status_line(colors, cx)
        };

        // Linux only: `Client` means we draw the window decorations (title
        // bar, caption buttons, resize border); `Server` means the compositor
        // fell back to drawing its own title bar. Always `Server` elsewhere.
        let client_tiling = match window.window_decorations() {
            gpui::Decorations::Client { tiling } => Some(tiling),
            gpui::Decorations::Server => None,
        };
        let system_title_bar =
            cfg!(any(target_os = "linux", target_os = "freebsd")) && client_tiling.is_none();

        // Custom title-bar strip. The system title bar is transparent (see
        // `main.rs`), so we paint this ourselves in the theme's `title-bar-bg`
        // and leave room on the left for the macOS traffic lights. The full bar
        // is a draggable layer; the dropdown pills sit on the left and the
        // update pill (if any) floats on the right, both above and outside that
        // drag area so clicks never start a window drag. Under a Linux system
        // title bar the strip carries only the pills and is dropped when empty.
        let theme = cx.global::<Theme>();
        let title_bar_bg = theme.title_bar_bg_for_active(window_active);
        let frame_fill = crate::glass::frame_fill(title_bar_bg, glass, title_bar_opacity);
        let title_bar_fg = theme.title_bar_fg();
        let update_pill = self.render_update_pill(cx);
        let caption = if cfg!(target_os = "windows") {
            Some((
                CAPTION_BUTTONS_WIDTH,
                caption_buttons(window, title_bar_fg, window_active).into_any_element(),
            ))
        } else if client_tiling.is_some() {
            Some(linux_caption_buttons(window, title_bar_fg, cx))
        } else {
            None
        };
        let mut drag_layer = div()
            .absolute()
            .inset_0()
            .window_control_area(gpui::WindowControlArea::Drag);
        if client_tiling.is_some() {
            // Linux has no hit-testing for `WindowControlArea::Drag`, so drive
            // the compositor's move / maximize / window menu from mouse events.
            let pending = self.title_drag_pending.clone();
            // The motion that starts the move is watched window-wide: a quick
            // flick can leave the title bar before the first move event lands.
            let watch_drag = gpui::canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let on_move = pending.clone();
                    window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, _| {
                        if phase == gpui::DispatchPhase::Capture && on_move.get() {
                            on_move.set(false);
                            if e.dragging() {
                                window.start_window_move();
                            }
                        }
                    });
                    let on_up = pending.clone();
                    window.on_mouse_event(move |_: &gpui::MouseUpEvent, _, _, _| on_up.set(false));
                },
            )
            .absolute()
            .size_full();
            let pending = self.title_drag_pending.clone();
            drag_layer = drag_layer
                .child(watch_drag)
                .on_mouse_down(gpui::MouseButton::Left, move |e, window, _| {
                    pending.set(e.click_count < 2);
                    if e.click_count >= 2 {
                        window.zoom_window();
                    }
                })
                .on_mouse_down(gpui::MouseButton::Right, |e, window, _| {
                    window.show_window_menu(e.position)
                });
        }
        #[cfg(target_os = "macos")]
        if client_tiling.is_none() {
            // With `app_owns_titlebar_drag: true` (see `main.rs`), AppKit
            // no longer intercepts title-bar drags over interactive controls
            // (`+`, buffer tabs, workspace switcher, update pill). Empty
            // title-bar clicks land here on `drag_layer`: single clicks hand
            // the original `LeftMouseDown` event straight to
            // `-[NSWindow performWindowDragWithEvent:]` via
            // `start_window_move()`, while double-clicks run the system
            // title-bar action (Zoom / Fill / Minimize / None).
            #[cfg(test)]
            let drag_starts = self.titlebar_drag_starts.clone();
            drag_layer = drag_layer.on_mouse_down(gpui::MouseButton::Left, move |e, window, _| {
                if e.click_count >= 2 {
                    window.titlebar_double_click();
                } else {
                    #[cfg(test)]
                    {
                        drag_starts.set(drag_starts.get() + 1);
                        let _ = window;
                    }
                    #[cfg(not(test))]
                    window.start_window_move();
                }
            });
        }
        let mut title_bar = div()
            .w_full()
            .h(TITLE_BAR_HEIGHT)
            .flex_none()
            .relative()
            .bg(if uses_backdrop {
                gpui::transparent_black()
            } else {
                title_bar_bg
            })
            .text_color(title_bar_fg)
            .text_size(px(13.))
            .child(drag_layer);
        let app_menus = if Self::shows_in_window_menubar() {
            cx.get_menus().unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_in_window_menubar = !app_menus.is_empty();
        let show_compact_menu =
            has_in_window_menubar && menu_bar_style == crate::settings::MenuBarStyle::Compact;
        let classic_menubar = (has_in_window_menubar
            && menu_bar_style == crate::settings::MenuBarStyle::Classic)
            .then(|| self.render_classic_menubar(&app_menus, colors, title_bar_bg, cx));
        // The default workspace switcher pill always lives in the title bar.
        let title_bar_has_content = true;
        let caption_width = caption.as_ref().map_or(px(0.), |(w, _)| *w);
        if let Some((_, buttons)) = caption {
            title_bar = title_bar.child(buttons);
        }
        // Title-bar strip: on Windows and Linux in compact mode (default), a
        // single hamburger icon button sits leftmost next to the workspace
        // switcher pill and buffer tabs (classic mode places the menu bar in a
        // slim row directly below the title bar so tabs keep full width). On
        // macOS the workspace switcher sits first past the traffic lights. The
        // outer row does NOT `.occlude()` so empty space between the tabs and
        // the right edge passes clicks straight through to `drag_layer` for
        // window dragging.
        {
            let row_left = if cfg!(target_os = "macos") {
                TITLE_LEFT_INSET + px(4.)
            } else {
                TITLE_LEFT_INSET
            };
            let row_right = if cfg!(target_os = "windows") {
                caption_width + px(6.)
            } else {
                caption_width + px(8.)
            };
            let mut row = div()
                .absolute()
                .left(row_left)
                .right(row_right)
                .top_0()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.));
            if show_compact_menu {
                row = row.child(self.render_compact_menu_trigger(&app_menus, colors, cx));
            }
            let mut switcher_slot = div()
                .occlude()
                .flex_none()
                .relative()
                .h_full()
                .flex()
                .items_center()
                .child(self.render_buffer_switcher_trigger(&buffer_switcher, colors, cx));
            if buffer_switcher.open {
                switcher_slot = switcher_slot.child(self.render_buffer_switcher_menu(
                    &buffer_switcher,
                    colors,
                    cx,
                ));
            }
            row = row.child(switcher_slot);
            if !titlebar_tabs.is_empty() {
                row = row.child(
                    div()
                        .flex_none()
                        .w(px(1.))
                        .h(px(16.))
                        .bg(colors.dim.opacity(0.28)),
                );
                row = row.child(self.render_titlebar_buffer_tabs(&titlebar_tabs, colors, cx));
            }
            // Non-occluding spacer: reserves a draggable handle on the right
            // even when many buffer tabs are open, and pushes the update pill
            // and "+" new-workspace button flush to the right edge.
            row = row.child(div().flex_1().min_w(px(24.)).h_full());
            if let Some(pill) = update_pill {
                row = row.child(pill);
            }
            let mut new_tab_slot = div()
                .occlude()
                .flex_none()
                .relative()
                .h_full()
                .flex()
                .items_center()
                .child(self.render_new_workspace_tab_button(&new_buffer_menu, colors, cx));
            if new_buffer_menu.open && new_buffer_menu.is_new_workspace_tab() {
                new_tab_slot =
                    new_tab_slot.child(self.render_new_buffer_menu(&new_buffer_menu, colors, cx));
            }
            row = row.child(new_tab_slot);
            if cfg!(target_os = "windows") {
                row = row.child(
                    div()
                        .flex_none()
                        .w(px(1.))
                        .h(px(16.))
                        .bg(colors.dim.opacity(0.25)),
                );
            }
            title_bar = title_bar.child(row);
        }

        // The editor fills the central region; when `buffer-bevel` is enabled,
        // add side/bottom spacing against the outer chrome so each leaf pane's
        // rounded, beveled card floats cleanly over the frame. When disabled,
        // panes sit flush edge-to-edge with a subtle top hairline below the
        // title bar.
        let has_docked_bottom = bottom.is_some() && !is_floating_modal;
        let show_title_bar = !system_title_bar || title_bar_has_content;
        let has_classic_menubar = classic_menubar.is_some();
        let flat_top_border = {
            let theme = cx.global::<Theme>();
            theme.color("window-divider", theme.buffer_bevel_outer())
        };
        let explorer_open = self.file_explorer.open;
        let explorer_position = cx
            .global::<crate::settings::Settings>()
            .file_explorer_position();
        let explorer_sidebar = explorer_open.then(|| {
            self.render_file_explorer(
                colors,
                font.clone(),
                window_active,
                has_docked_bottom,
                window,
                cx,
            )
        });
        let mut editor_area = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .font(font.clone())
            .child(self.editor.clone());
        if buffer_bevel {
            let pl = if explorer_open
                && explorer_position == crate::settings::FileExplorerPosition::Left
            {
                px(0.)
            } else {
                px(6.)
            };
            let pr = if explorer_open
                && explorer_position == crate::settings::FileExplorerPosition::Right
            {
                px(0.)
            } else {
                px(6.)
            };
            editor_area = editor_area
                .pl(pl)
                .pr(pr)
                .pb(px(if has_docked_bottom { 3. } else { 6. }));
        }

        let mut main_content = div().flex_1().min_h_0().w_full().flex().flex_row();
        if !buffer_bevel && show_title_bar && !has_classic_menubar {
            main_content = main_content.border_t_1().border_color(flat_top_border);
        }
        main_content = match (explorer_sidebar, explorer_position) {
            (Some(sidebar), crate::settings::FileExplorerPosition::Left) => {
                main_content.child(sidebar).child(editor_area)
            }
            (Some(sidebar), crate::settings::FileExplorerPosition::Right) => {
                main_content.child(editor_area).child(sidebar)
            }
            (None, _) => main_content.child(editor_area),
        };

        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .bg(frame_fill)
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _window, cx| {
                this.explorer_handle_mouse_move(f32::from(ev.position.x), cx);
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.explorer_end_resize();
                    // Cancel any pending `+` or pane split hold timer if the
                    // pointer dragged off the trigger button and released
                    // elsewhere in the window.
                    this.cancel_new_tab_hold();
                    this.editor.update(cx, |editor, _| {
                        editor.cancel_split_button_hold();
                        editor.clear_new_buffer_menu_opened_by_hold();
                    });
                }),
            )
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _window, cx| {
                if this.has_open_app_menu() && ev.keystroke.key == "escape" {
                    this.close_app_menu(cx);
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape"
                    && this.file_explorer.delete_confirm.is_some()
                {
                    this.file_explorer.delete_confirm = None;
                    cx.notify();
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape" && this.file_explorer.context_menu.is_some()
                {
                    this.file_explorer.context_menu = None;
                    cx.notify();
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape"
                    && this.editor.read(cx).close_confirm_sheet_view().is_some()
                {
                    this.editor
                        .update(cx, |editor, cx| editor.close_confirm_cancel(cx));
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape"
                    && this.editor.read(cx).new_buffer_menu_is_open()
                {
                    this.editor
                        .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
                    cx.stop_propagation();
                }
            }))
            .when(show_title_bar, |root| root.child(title_bar))
            .when_some(classic_menubar, |root, bar| root.child(bar))
            .child(main_content)
            .when_some(bottom, |root, bottom| {
                if is_floating_modal {
                    // Float Helm & Transient directly over the editor so the
                    // live syntax-highlighted buffer blurs softly through them.
                    root.child(
                        div()
                            .occlude()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .font(font.clone())
                            .child(bottom),
                    )
                } else {
                    root.child(div().w_full().font(font.clone()).child(bottom))
                }
            });
        let top_sheet_offset = if show_title_bar {
            TITLE_BAR_HEIGHT
        } else {
            px(0.)
        } + if has_classic_menubar {
            menubar::CLASSIC_MENUBAR_HEIGHT
        } else {
            px(0.)
        } + px(10.);
        // Top close-confirmation sheet takes highest priority over menus so the
        // user can't miss an unsaved-changes guard.
        if let Some(sheet) = close_confirm {
            root = root
                .child(self.render_close_confirm_backdrop(cx))
                .child(self.render_close_confirm_sheet(sheet, top_sheet_offset, colors, font, cx));
        } else if let Some(confirm) = self.file_explorer.delete_confirm.clone() {
            root = root.child(self.render_explorer_delete_confirm(
                &confirm,
                top_sheet_offset,
                colors,
                font,
                cx,
            ));
        } else if let Some(exp_menu) = self.file_explorer.context_menu.clone() {
            root = root
                .child(self.render_explorer_context_menu_backdrop(cx))
                .child(self.render_explorer_context_menu(
                    &exp_menu,
                    window.viewport_size(),
                    colors,
                    font,
                    cx,
                ));
        } else if let Some(menu) = &context_menu {
            root = root
                .child(self.render_context_menu_backdrop(cx))
                .child(self.render_context_menu(menu, window.viewport_size(), colors, cx));
        } else if self.has_open_app_menu() {
            root = root.child(self.render_app_menubar_backdrop(cx));
        } else if buffer_switcher.open || new_buffer_menu.open {
            root = root.child(self.render_titlebar_dropdown_backdrop(cx));
            if new_buffer_menu.open
                && let crate::editor::NewBufferMenuTarget::SplitPane { anchor, .. } =
                    new_buffer_menu.target
            {
                root = root.child(self.render_split_new_buffer_menu(
                    &new_buffer_menu,
                    anchor,
                    window.viewport_size(),
                    colors,
                    cx,
                ));
            }
        } else if let Some(popover) = self.render_tab_hover_popover(&titlebar_tabs, colors, cx) {
            root = root.child(popover);
        }
        match client_tiling {
            Some(tiling) => client_frame(root, tiling, colors.dim.opacity(0.4), window),
            None => root.into_any_element(),
        }
    }
}
