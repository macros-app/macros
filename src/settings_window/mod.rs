//! Native Settings OS window (`Macros → Settings…`, `Cmd-,` / `Ctrl-,`,
//! `M-x settings`).
//!
//! Opens as a standalone singleton window styled from the active [`Theme`].
//! Every change persists immediately to `<config_dir>/settings.json` (or
//! `<state_dir>/multiplexer/config.json` for Multiplexer settings) and broadcasts live across
//! all open [`Workspace`] windows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, Bounds, ColorExt, Context, Entity, FocusHandle, Global, KeyDownEvent, Pixels,
    ScrollHandle, SharedString, Subscription, WeakEntity, Window, WindowAppearance, WindowBounds,
    WindowHandle, WindowOptions, div, prelude::*, px, size,
};

use crate::editor::Editor;
use crate::gui_settings::{EditingMode, GuiSettingsState, ThemeMode};
use crate::multiplexer::config::{
    AuthPolicyKind, SavedMultiplexerConfig, TransportMode, load_config as load_multiplexer_config,
};
use crate::multiplexer::multiplexer_state_dir;
use crate::plugins::PluginSource;
use crate::script::EditorCommand;
use crate::settings::{OptionValue, Settings};
use crate::theme::Theme;

mod broadcast;
mod controls;
mod languages_tab;
mod mcp_tab;
mod multiplexer_tab;
mod plugins_tab;
mod secrets_tab;
mod tabs;
mod terminal_tab;
mod text_field;

#[cfg(test)]
pub(crate) use broadcast::apply_theme_all_windows;
pub(crate) use broadcast::{
    apply_dark_theme_all_windows, apply_editing_mode_all_windows, apply_light_theme_all_windows,
    apply_lsp_all_windows, apply_option_all_windows, apply_options_all_windows_except,
    apply_theme_mode_all_windows, dispatch_multiplexer_command, load_plugin_all_windows,
    open_init_scm_in_workspace, open_lsp_log_in_workspace, open_mcp_info_in_workspace,
    open_multiplexer_dashboard_in_workspace, remove_plugin_all_windows, reset_all_gui_settings,
    reset_dark_theme_all_windows, reset_editing_mode_all_windows, reset_light_theme_all_windows,
    reset_lsp_all_windows, reset_option_all_windows, reset_options_all_windows_except,
    reset_theme_mode_all_windows, restart_lsp_all_windows, save_plugins_list,
    set_plugin_enabled_all_windows, sync_system_theme_all_windows,
};
use controls::Palette;
use text_field::{
    TEXT_FIELD_CARET_W, TextFieldLayout, TextFieldState, closest_char_for_x,
    compute_text_field_scroll_x, is_masked_field,
};

/// Tracks every open [`Workspace`]'s [`Editor`] entity via weak handles so the
/// Settings window can read/update all editors directly without borrowing any
/// `WindowHandle` (which would panic in GPUI if that window is already on the
/// call stack).
#[derive(Default)]
struct OpenEditors {
    editors: Vec<WeakEntity<Editor>>,
}

impl Global for OpenEditors {}

/// Register a newly constructed [`Workspace`]'s [`Editor`] so the Settings
/// window can observe and broadcast changes to it across all open windows.
pub(crate) fn register_editor(editor: &Entity<Editor>, cx: &mut App) {
    let weak = editor.downgrade();
    let list = cx.default_global::<OpenEditors>();
    list.editors.retain(|w| w.upgrade().is_some());
    if !list
        .editors
        .iter()
        .any(|w| w.entity_id() == weak.entity_id())
    {
        list.editors.push(weak);
    }
    if let Some(sync) = cx
        .try_global::<crate::authinfo::SecretsVault>()
        .and_then(crate::authinfo::SecretsVault::sync_snapshot)
    {
        editor.read(cx).sync_authinfo(sync);
    }
}

/// Apply an `authinfo.gpg` / session-secret state update to the Settings
/// global vault and broadcast it to every open [`Editor`] except `exclude`,
/// refreshing all windows (including an open Settings window).
pub(crate) fn sync_authinfo_all_windows_except(
    sync: crate::authinfo::AuthinfoSync,
    exclude: Option<gpui::EntityId>,
    cx: &mut App,
) {
    if cx.has_global::<crate::authinfo::SecretsVault>() {
        cx.update_global::<crate::authinfo::SecretsVault, _>(|state, _| {
            state.apply_sync(&sync);
        });
    } else {
        let mut state = crate::authinfo::SecretsVault::default();
        state.apply_sync(&sync);
        cx.set_global(state);
    }
    for ed in live_editors(cx) {
        if Some(ed.entity_id()) == exclude {
            continue;
        }
        ed.read(cx).sync_authinfo(sync.clone());
    }
    cx.refresh_windows();
}

/// All currently live [`Editor`] entities across open [`Workspace`] windows.
pub(crate) fn live_editors(cx: &App) -> Vec<Entity<Editor>> {
    cx.try_global::<OpenEditors>()
        .map(|list| list.editors.iter().filter_map(|w| w.upgrade()).collect())
        .unwrap_or_default()
}

/// The [`Editor`] that currently owns an active multiplexer host (if any), else the
/// first live [`Editor`].
fn primary_multiplexer_editor(cx: &App) -> Option<Entity<Editor>> {
    let editors = live_editors(cx);
    editors
        .iter()
        .find(|ed| ed.read(cx).multiplexer_has_active_host())
        .cloned()
        .or_else(|| editors.into_iter().next())
}

/// Schedule opening (or focusing) the native Settings OS window on the next
/// foreground turn, after any active window/action stack frame has unwound.
pub fn open_settings_window_async(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(open_settings_window);
    })
    .detach();
}

/// Schedule opening (or focusing) the native Settings OS window directly on
/// `tab` (e.g. `Window → Buffer Multiplexer…`).
pub(crate) fn open_settings_window_tab_async(tab: SettingsTab, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(move |cx| open_settings_window_tab(tab, cx));
    })
    .detach();
}

/// Tracks the open singleton Settings OS window (if any).
#[derive(Default)]
struct SettingsWindowSlot {
    handle: Option<WindowHandle<SettingsWindow>>,
}

impl Global for SettingsWindowSlot {}

/// Open the native Settings OS window, or bring it to the front if it is
/// already open.
pub fn open_settings_window(cx: &mut App) {
    open_settings_window_inner(None, cx);
}

/// Open the native Settings OS window focused on `tab`.
pub(crate) fn open_settings_window_tab(tab: SettingsTab, cx: &mut App) {
    open_settings_window_inner(Some(tab), cx);
}

fn open_settings_window_inner(initial_tab: Option<SettingsTab>, cx: &mut App) {
    if let Some(handle) = cx
        .try_global::<SettingsWindowSlot>()
        .and_then(|slot| slot.handle)
        && handle
            .update(cx, |view, window, cx| {
                if let Some(tab) = initial_tab {
                    view.active_tab = tab;
                    view.open_dropdown = None;
                    view.active_field = None;
                    if tab == SettingsTab::Languages {
                        view.trigger_lsp_path_scan(cx);
                    } else if tab == SettingsTab::Mcp {
                        view.trigger_mcp_client_scan(cx);
                    } else if tab == SettingsTab::Secrets {
                        view.refresh_gpg_status(cx);
                        view.refresh_secrets_from_disk(cx);
                    } else if tab == SettingsTab::Plugins {
                        view.refresh_secrets_from_disk(cx);
                        view.trigger_plugin_binary_scan(cx);
                    }
                }
                view.sync_from_disk_and_editors(cx);
                window.activate();
                cx.notify();
            })
            .is_ok()
    {
        cx.activate(true);
        return;
    }

    let bounds = Bounds::centered(None, size(px(820.0), px(620.0)), cx);
    let initial_backdrop = cx
        .try_global::<Settings>()
        .map(|s| crate::glass::uses_window_backdrop(s.liquid_glass(), s.title_bar_opacity()))
        .unwrap_or(true);
    let mut window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Settings".into()),
            appears_transparent: true,
            // Vertically center the 12px macOS traffic lights inside the
            // 40px custom title bar (`(40 - 12) / 2 = 14`), matching the
            // main Workspace window.
            traffic_light_position: Some(gpui::point(px(14.), px(14.))),
        }),
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        app_id: Some("macros".into()),
        focus: true,
        show: true,
        ..Default::default()
    };
    crate::glass::configure_window_options(&mut window_options, initial_backdrop);
    let Ok(handle) = cx.open_window(window_options, |window, cx| {
        cx.new(|cx| {
            let mut view = SettingsWindow::new(window, cx);
            if let Some(tab) = initial_tab {
                view.active_tab = tab;
                if tab == SettingsTab::Languages {
                    view.trigger_lsp_path_scan(cx);
                } else if tab == SettingsTab::Mcp {
                    view.trigger_mcp_client_scan(cx);
                } else if tab == SettingsTab::Secrets {
                    view.refresh_gpg_status(cx);
                    view.refresh_secrets_from_disk(cx);
                } else if tab == SettingsTab::Plugins {
                    view.refresh_secrets_from_disk(cx);
                    view.trigger_plugin_binary_scan(cx);
                }
            }
            view
        })
    }) else {
        return;
    };

    cx.set_global(SettingsWindowSlot {
        handle: Some(handle),
    });
    let _ = handle.update(cx, |view, window, cx| {
        window.focus(&view.focus_handle, cx);
        window.activate();
    });
    cx.activate(true);
}

// --- SettingsWindow view state -----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    General,
    Appearance,
    Editing,
    Terminal,
    Languages,
    Plugins,
    Secrets,
    Mcp,
    Multiplexer,
}

impl SettingsTab {
    const ALL: &'static [SettingsTab] = &[
        SettingsTab::General,
        SettingsTab::Appearance,
        SettingsTab::Editing,
        SettingsTab::Terminal,
        SettingsTab::Languages,
        SettingsTab::Plugins,
        SettingsTab::Secrets,
        SettingsTab::Mcp,
        SettingsTab::Multiplexer,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Editing => "Editing",
            SettingsTab::Terminal => "Terminal",
            SettingsTab::Languages => "Languages & LSP",
            SettingsTab::Plugins => "Plugins",
            SettingsTab::Secrets => "Secrets",
            SettingsTab::Mcp => "MCP",
            SettingsTab::Multiplexer => "Server",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            SettingsTab::General => "Editing paradigm, startup behavior, and background services",
            SettingsTab::Appearance => "Theme, typography, cursor style, and window chrome",
            SettingsTab::Editing => "Indentation, wrapping, completion, and file handling",
            SettingsTab::Terminal => {
                "Shell program, scrollback, cursor, shell integration, and terminal behavior"
            }
            SettingsTab::Languages => {
                "Language servers, PATH detection, formatting, and live code intelligence"
            }
            SettingsTab::Plugins => {
                "Install Git or local Steel plugins and configure their options"
            }
            SettingsTab::Secrets => {
                "Encrypted authinfo.gpg credentials store for plugins and packages"
            }
            SettingsTab::Mcp => {
                "Built-in Model Context Protocol server and AI CLI client integrations"
            }
            SettingsTab::Multiplexer => {
                "Remote buffer sharing, Tailscale/HTTPS hosting, and saved hosts"
            }
        }
    }
}

/// Identifier for dropdown popups in the Settings window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum DropdownId {
    EditingMode,
    StartupBuffer,
    SplitAction,
    MagitDisplayMode,
    FileExplorerStyle,
    FileExplorerPosition,
    DarkTheme,
    LightTheme,
    FontFamily,
    CursorStyle,
    CompletionStyle,
    TerminalShell,
    TerminalCursorStyle,
    TerminalClipboardPolicy,
    TerminalSplitAction,
    MultiplexerTransport,
    MultiplexerAuthPolicy,
    MultiplexerResizePolicy,
    PluginOption(String),
    PluginSecret(String),
}

impl DropdownId {
    pub(super) fn id_key(&self) -> String {
        match self {
            Self::EditingMode => "editing-mode".into(),
            Self::StartupBuffer => "startup-buffer".into(),
            Self::SplitAction => "split-action".into(),
            Self::MagitDisplayMode => "magit-display-mode".into(),
            Self::FileExplorerStyle => "file-explorer".into(),
            Self::FileExplorerPosition => "file-explorer-position".into(),
            Self::DarkTheme => "dark-theme".into(),
            Self::LightTheme => "light-theme".into(),
            Self::FontFamily => "font-family".into(),
            Self::CursorStyle => "cursor-style".into(),
            Self::CompletionStyle => "completion-style".into(),
            Self::TerminalShell => "terminal-shell".into(),
            Self::TerminalCursorStyle => "terminal-cursor-style".into(),
            Self::TerminalClipboardPolicy => "terminal-clipboard-policy".into(),
            Self::TerminalSplitAction => "terminal-split-action".into(),
            Self::MultiplexerTransport => "multiplexer-transport".into(),
            Self::MultiplexerAuthPolicy => "multiplexer-auth-policy".into(),
            Self::MultiplexerResizePolicy => "multiplexer-resize-policy".into(),
            Self::PluginOption(k) => format!("plugin-opt-{k}"),
            Self::PluginSecret(k) => format!("plugin-secret-{k}"),
        }
    }
}

/// Identifier for editable text inputs in the Settings window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum FieldId {
    FontFilter,
    TerminalShell,
    TerminalTerm,
    TerminalScrollback,
    TerminalNotifyMinSeconds,
    TerminalPassthroughKeys,
    LspFilter,
    LspCommand,
    PluginUrl,
    PluginRef,
    PluginOption(String),
    SecretsPassphrase,
    SecretsFilter,
    SecretHost,
    SecretUser,
    SecretPort,
    SecretPassword,
    SecretsNewPassphrase,
    SecretsConfirmPassphrase,
    MultiplexerHostname,
    MultiplexerLocalPort,
    MultiplexerAllowlist,
    MultiplexerControlUrl,
    MultiplexerExcludePatterns,
    MultiplexerAttachTarget,
    MultiplexerAttachAlias,
}

impl FieldId {
    pub(super) fn id_key(&self) -> String {
        match self {
            Self::FontFilter => "font-filter".into(),
            Self::TerminalShell => "terminal-shell".into(),
            Self::TerminalTerm => "terminal-term".into(),
            Self::TerminalScrollback => "terminal-scrollback".into(),
            Self::TerminalNotifyMinSeconds => "terminal-notify-min-seconds".into(),
            Self::TerminalPassthroughKeys => "terminal-passthrough-keys".into(),
            Self::LspFilter => "lsp-filter".into(),
            Self::LspCommand => "lsp-command".into(),
            Self::PluginUrl => "plugin-url".into(),
            Self::PluginRef => "plugin-ref".into(),
            Self::PluginOption(k) => format!("plugin-opt-{k}"),
            Self::SecretsPassphrase => "secrets-passphrase".into(),
            Self::SecretsFilter => "secrets-filter".into(),
            Self::SecretHost => "secret-host".into(),
            Self::SecretUser => "secret-user".into(),
            Self::SecretPort => "secret-port".into(),
            Self::SecretPassword => "secret-password".into(),
            Self::SecretsNewPassphrase => "secrets-new-passphrase".into(),
            Self::SecretsConfirmPassphrase => "secrets-confirm-passphrase".into(),
            Self::MultiplexerHostname => "multiplexer-hostname".into(),
            Self::MultiplexerLocalPort => "multiplexer-local-port".into(),
            Self::MultiplexerAllowlist => "multiplexer-allowlist".into(),
            Self::MultiplexerControlUrl => "multiplexer-control-url".into(),
            Self::MultiplexerExcludePatterns => "multiplexer-exclude-patterns".into(),
            Self::MultiplexerAttachTarget => "multiplexer-attach-target".into(),
            Self::MultiplexerAttachAlias => "multiplexer-attach-alias".into(),
        }
    }
}

/// Staged plugin installation awaiting explicit user trust confirmation.
#[derive(Debug, Clone)]
pub(super) struct PendingPluginInstall {
    pub id: String,
    pub source: PluginSource,
}

/// Transient banner shown at the top of the Settings pane.
#[derive(Debug, Clone)]
pub(super) enum StatusNote {
    Info(SharedString),
    /// Auto-clears once the host finishes connecting, errors, or disconnects.
    ConnectingHost(String),
    /// Auto-clears once the server reaches a live or terminal state.
    StartingServer,
}

impl StatusNote {
    fn text(&self) -> SharedString {
        match self {
            StatusNote::Info(msg) => msg.clone(),
            StatusNote::ConnectingHost(alias) => format!("Connecting to {alias}…").into(),
            StatusNote::StartingServer => "Starting server…".into(),
        }
    }
}

pub struct SettingsWindow {
    pub(super) active_tab: SettingsTab,
    pub(super) focus_handle: FocusHandle,
    pub(super) open_dropdown: Option<DropdownId>,
    pub(super) active_field: Option<FieldId>,
    pub(super) fields: HashMap<FieldId, TextFieldState>,
    pub(super) field_layouts: HashMap<FieldId, TextFieldLayout>,
    pub(super) caret_visible: bool,
    caret_blink_token: u64,
    dragging_field: Option<FieldId>,
    drag_last_x: f32,
    drag_scroll_token: u64,
    pub(super) installed_fonts: Vec<String>,
    pub(super) installed_shells: Vec<String>,
    pub(super) lsp_detected_paths: HashMap<String, Option<PathBuf>>,
    pub(super) lsp_scanning: bool,
    pub(super) mcp_client_states: Vec<crate::mcp::clients::McpClientState>,
    pub(super) mcp_scanning: bool,
    pub(super) expanded_lsp: Option<String>,
    pub(super) expanded_plugin: Option<String>,
    pub(super) pending_plugin_install: Option<PendingPluginInstall>,
    pub(super) plugin_busy: Option<String>,
    pub(super) plugin_binary_checks: HashMap<String, Vec<crate::plugins::PluginBinaryCheck>>,
    pub(super) plugin_binaries_scanning: bool,
    pub(super) plugin_binary_scan_token: u64,
    pub(super) secrets_gpg_status: Option<Result<PathBuf, String>>,
    pub(super) secrets_busy: bool,
    pub(super) secrets_show_change_pass: bool,
    /// Currently revealed row: `(is_session_only, host, user, port)`.
    pub(super) revealed_secret: Option<(bool, String, String, String)>,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) status_note: Option<StatusNote>,
    pub(super) window_appearance: WindowAppearance,
    last_glass: Option<(bool, bool)>,
    _window_activation_sub: Subscription,
    _window_appearance_sub: Subscription,
    _editor_subs: Vec<Subscription>,
}

impl SettingsWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_activation_sub = cx.observe_window_activation(window, |_, _, cx| cx.notify());
        let window_appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            this.window_appearance = window.appearance();
            this.last_glass = None;
            sync_system_theme_all_windows(this.window_appearance, cx);
            cx.notify();
        });
        // Collect installed system fonts once, pinning the bundled Lilex font
        // at the top so first-time users can always find the default easily.
        let mut fonts = window.text_system().all_font_names();
        fonts.sort_by_key(|f| f.to_ascii_lowercase());
        fonts.dedup();
        fonts.retain(|f| {
            f != "Lilex"
                && f != "Macros Plot"
                && f != crate::settings::BUNDLED_SYMBOL_FALLBACK_FONT
                && !f.starts_with('.')
        });
        fonts.insert(0, "Lilex".to_string());

        let mut this = Self {
            active_tab: SettingsTab::General,
            focus_handle: cx.focus_handle(),
            open_dropdown: None,
            active_field: None,
            fields: HashMap::new(),
            field_layouts: HashMap::new(),
            caret_visible: true,
            caret_blink_token: 0,
            dragging_field: None,
            drag_last_x: 0.0,
            drag_scroll_token: 0,
            installed_fonts: fonts,
            installed_shells: terminal_tab::detect_installed_shells(),
            lsp_detected_paths: HashMap::new(),
            lsp_scanning: false,
            mcp_client_states: Vec::new(),
            mcp_scanning: false,
            expanded_lsp: None,
            expanded_plugin: None,
            pending_plugin_install: None,
            plugin_busy: None,
            plugin_binary_checks: HashMap::new(),
            plugin_binaries_scanning: false,
            plugin_binary_scan_token: 0,
            secrets_gpg_status: None,
            secrets_busy: false,
            secrets_show_change_pass: false,
            revealed_secret: None,
            scroll_handle: ScrollHandle::new(),
            status_note: None,
            window_appearance: window.appearance(),
            last_glass: None,
            _window_activation_sub: window_activation_sub,
            _window_appearance_sub: window_appearance_sub,
            _editor_subs: Vec::new(),
        };
        this.sync_from_disk_and_editors(cx);
        this
    }

    /// Refresh Multiplexer text field buffers from persisted/effective config and
    /// subscribe to open Workspace editors so live multiplexer & theme changes reflect
    /// immediately in this window.
    fn sync_from_disk_and_editors(&mut self, cx: &mut Context<Self>) {
        self._editor_subs.clear();
        for editor in live_editors(cx) {
            let sub = cx.observe(&editor, |_, _, cx| cx.notify());
            self._editor_subs.push(sub);
        }
        self.load_multiplexer_field_buffers(cx);
        self.load_terminal_field_buffers(cx);
        if self.active_tab == SettingsTab::Mcp {
            self.refresh_mcp_client_statuses(cx);
        } else if self.active_tab == SettingsTab::Secrets {
            self.refresh_secrets_from_disk(cx);
        } else if self.active_tab == SettingsTab::Plugins {
            self.refresh_secrets_from_disk(cx);
            self.trigger_plugin_binary_scan(cx);
        }
    }

    pub(super) fn load_multiplexer_field_buffers(&mut self, cx: &Context<Self>) {
        let cfg = self.current_multiplexer_config(cx);
        let set_if_idle = |fields: &mut HashMap<FieldId, TextFieldState>,
                           active: &Option<FieldId>,
                           id: FieldId,
                           val: String| {
            if active.as_ref() != Some(&id) {
                fields.insert(id, TextFieldState::new(val));
            }
        };
        set_if_idle(
            &mut self.fields,
            &self.active_field,
            FieldId::MultiplexerHostname,
            cfg.hostname,
        );
        set_if_idle(
            &mut self.fields,
            &self.active_field,
            FieldId::MultiplexerLocalPort,
            cfg.local_https_port.to_string(),
        );
        set_if_idle(
            &mut self.fields,
            &self.active_field,
            FieldId::MultiplexerAllowlist,
            cfg.allowlist.join(", "),
        );
        set_if_idle(
            &mut self.fields,
            &self.active_field,
            FieldId::MultiplexerControlUrl,
            cfg.control_url,
        );
        set_if_idle(
            &mut self.fields,
            &self.active_field,
            FieldId::MultiplexerExcludePatterns,
            cfg.exclude_patterns.join(", "),
        );
        self.fields
            .entry(FieldId::MultiplexerAttachTarget)
            .or_default();
        self.fields
            .entry(FieldId::MultiplexerAttachAlias)
            .or_default();
        self.fields.entry(FieldId::FontFilter).or_default();
        self.fields.entry(FieldId::LspFilter).or_default();
        self.fields.entry(FieldId::PluginUrl).or_default();
        self.fields.entry(FieldId::PluginRef).or_default();
    }

    pub(super) fn current_editing_mode(&self, cx: &Context<Self>) -> EditingMode {
        if let Some(ed) = live_editors(cx).into_iter().next() {
            return ed.read(cx).editing_mode();
        }
        cx.try_global::<GuiSettingsState>()
            .and_then(|s| s.saved.editing_mode)
            .unwrap_or(EditingMode::Emacs)
    }

    pub(super) fn current_theme_mode(&self, cx: &Context<Self>) -> ThemeMode {
        if let Some(state) = cx.try_global::<GuiSettingsState>()
            && state.saved.has_theme_settings()
        {
            return state.effective_theme_mode();
        }
        if let Some(active) = cx.global::<Theme>().active_name() {
            return if crate::runtime::theme_is_light(active) {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            };
        }
        cx.try_global::<GuiSettingsState>()
            .map(GuiSettingsState::effective_theme_mode)
            .unwrap_or(ThemeMode::Dark)
    }

    pub(super) fn current_dark_theme_name(&self, cx: &Context<Self>) -> String {
        if let Some(state) = cx.try_global::<GuiSettingsState>()
            && (state.saved.dark_theme.is_some()
                || state
                    .saved
                    .theme
                    .as_deref()
                    .is_some_and(|t| !crate::runtime::theme_is_light(t)))
        {
            return state.effective_dark_theme().to_string();
        }
        if let Some(active) = cx.global::<Theme>().active_name()
            && !crate::runtime::theme_is_light(active)
        {
            return active.to_string();
        }
        cx.try_global::<GuiSettingsState>()
            .map(|s| s.effective_dark_theme().to_string())
            .unwrap_or_else(|| crate::gui_settings::DEFAULT_DARK_THEME.to_string())
    }

    pub(super) fn current_light_theme_name(&self, cx: &Context<Self>) -> String {
        if let Some(state) = cx.try_global::<GuiSettingsState>()
            && (state.saved.light_theme.is_some()
                || state
                    .saved
                    .theme
                    .as_deref()
                    .is_some_and(crate::runtime::theme_is_light))
        {
            return state.effective_light_theme().to_string();
        }
        if let Some(active) = cx.global::<Theme>().active_name()
            && crate::runtime::theme_is_light(active)
        {
            return active.to_string();
        }
        cx.try_global::<GuiSettingsState>()
            .map(|s| s.effective_light_theme().to_string())
            .unwrap_or_else(|| crate::gui_settings::DEFAULT_LIGHT_THEME.to_string())
    }

    pub(super) fn current_multiplexer_config(&self, cx: &Context<Self>) -> SavedMultiplexerConfig {
        if let Some(ed) = primary_multiplexer_editor(cx) {
            return ed.read(cx).effective_multiplexer_config(cx);
        }
        load_multiplexer_config(&multiplexer_state_dir())
    }

    pub(super) fn current_multiplexer_snapshot(
        &self,
        cx: &Context<Self>,
    ) -> crate::script::MultiplexerUiSnapshot {
        if let Some(ed) = primary_multiplexer_editor(cx) {
            return ed.read(cx).multiplexer_ui_snapshot_app(cx);
        }
        let cfg = load_multiplexer_config(&multiplexer_state_dir());
        let saved = crate::multiplexer::config::load_hosts(&multiplexer_state_dir());
        let mut snap = crate::script::MultiplexerUiSnapshot::default();
        snap.config.transport = match cfg.transport {
            TransportMode::Tailnet => "tailscale".into(),
            TransportMode::LocalHttps => "local-https".into(),
        };
        snap.config.device_name = cfg.hostname;
        snap.config.auth_policy = match cfg.auth_policy {
            AuthPolicyKind::OwnerOnly => "owner-only".into(),
            AuthPolicyKind::TailnetAllowlist => "tailnet-allowlist".into(),
            AuthPolicyKind::Token => "token".into(),
        };
        snap.config.allowlist = cfg.allowlist;
        snap.config.local_port = cfg.local_https_port;
        snap.config.control_url = cfg.control_url;
        snap.config.ephemeral = cfg.ephemeral;
        snap.config.auto_start = cfg.auto_start;
        snap.config.auto_reconnect = cfg.auto_reconnect;
        snap.paired_devices =
            crate::multiplexer::tokens::load_paired_tokens(&multiplexer_state_dir())
                .into_iter()
                .map(|r| crate::script::MultiplexerPairedDeviceSnap {
                    id: r.id,
                    device_name: r.device_name,
                    access: match r.level {
                        crate::multiplexer::AccessLevel::Owner => "owner".into(),
                        crate::multiplexer::AccessLevel::ReadWrite => "rw".into(),
                        crate::multiplexer::AccessLevel::ReadOnly => "ro".into(),
                    },
                    created_at: r.created_at,
                    last_seen: r.last_seen,
                })
                .collect();
        snap.saved_hosts = saved
            .into_iter()
            .map(|h| crate::script::MultiplexerSavedHostSnap {
                alias: h.alias,
                url: h.url,
                fingerprint: h.cert_fingerprint.unwrap_or_default(),
                has_token: h.token.as_deref().is_some_and(|t| !t.is_empty()),
            })
            .collect();
        snap
    }

    /// Show the vertical caret immediately and restart the idle blink cycle.
    pub(super) fn reset_caret_blink(&mut self, cx: &mut Context<Self>) {
        self.caret_visible = true;
        self.caret_blink_token = self.caret_blink_token.wrapping_add(1);
        self.schedule_caret_blink(cx);
    }

    fn stop_caret_blink(&mut self) {
        self.caret_blink_token = self.caret_blink_token.wrapping_add(1);
        self.caret_visible = true;
    }

    fn schedule_caret_blink(&mut self, cx: &mut Context<Self>) {
        if self.active_field.is_none() {
            return;
        }
        let settings = cx.global::<Settings>();
        if !settings.cursor_blink() {
            return;
        }
        let interval = Duration::from_millis(settings.cursor_blink_interval());
        let token = self.caret_blink_token;
        let timer = cx.background_executor().timer(interval);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |win, cx| {
                if win.caret_blink_token != token || win.active_field.is_none() {
                    return;
                }
                if !cx.global::<Settings>().cursor_blink() {
                    if !win.caret_visible {
                        win.caret_visible = true;
                        cx.notify();
                    }
                    return;
                }
                win.caret_visible = !win.caret_visible;
                cx.notify();
                win.schedule_caret_blink(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Focus `id` on mouse-down, placing the caret at the clicked character
    /// (or selecting all on double-click) and starting a drag selection.
    pub(super) fn mouse_down_field(
        &mut self,
        id: FieldId,
        mouse_x: Pixels,
        click_count: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let already_active = self.active_field.as_ref() == Some(&id);
        if let Some(prev) = self.active_field.clone()
            && prev != id
        {
            if let Some(f) = self.fields.get_mut(&prev) {
                f.selection_anchor = None;
                f.scroll_x = 0.0;
            }
            self.commit_field(prev, cx);
        }
        if id != FieldId::FontFilter {
            self.open_dropdown = None;
        }
        self.active_field = Some(id.clone());

        if click_count >= 2 {
            self.fields.entry(id).or_default().select_all();
            self.stop_field_drag();
        } else {
            let layout = self.field_layouts.get(&id).cloned();
            let field = self.fields.entry(id.clone()).or_default();
            if let Some(layout) = layout {
                let rel_x = f32::from(mouse_x) - layout.origin_x;
                let base_scroll = if already_active {
                    field.scroll_x
                } else {
                    layout.scroll_x
                };
                let char_idx = closest_char_for_x(&layout.char_x_offsets, base_scroll + rel_x);
                field.set_cursor(char_idx, shift && already_active);
                let caret_x = layout
                    .char_x_offsets
                    .get(field.cursor)
                    .copied()
                    .unwrap_or(0.0);
                let text_w = layout.char_x_offsets.last().copied().unwrap_or(0.0);
                field.scroll_x = compute_text_field_scroll_x(
                    base_scroll,
                    caret_x,
                    text_w,
                    layout.inner_width,
                    TEXT_FIELD_CARET_W,
                );
            } else {
                field.move_end(false);
            }
            self.dragging_field = Some(id);
            self.drag_last_x = f32::from(mouse_x);
            self.drag_scroll_token = self.drag_scroll_token.wrapping_add(1);
        }

        self.reset_caret_blink(cx);
        cx.notify();
    }

    fn stop_field_drag(&mut self) {
        self.dragging_field = None;
        self.drag_scroll_token = self.drag_scroll_token.wrapping_add(1);
    }

    /// Update caret + selection + horizontal scroll while dragging inside or
    /// past the left/right edges of a text field.
    pub(super) fn drag_field_to_x(&mut self, mouse_x: f32, cx: &mut Context<Self>) {
        let Some(id) = self.dragging_field.clone() else {
            return;
        };
        self.drag_last_x = mouse_x;
        let Some(layout) = self.field_layouts.get(&id).cloned() else {
            return;
        };
        let rel_x = mouse_x - layout.origin_x;
        let text_w = layout.char_x_offsets.last().copied().unwrap_or(0.0);
        let max_scroll = (text_w + TEXT_FIELD_CARET_W - layout.inner_width).max(0.0);
        let field = self.fields.entry(id.clone()).or_default();

        let (target_x, out_of_bounds) = if rel_x < 0.0 {
            let step = ((-rel_x) * 0.5).clamp(6.0, 28.0);
            field.scroll_x = (field.scroll_x - step).max(0.0);
            (field.scroll_x, field.scroll_x > 0.0)
        } else if rel_x > layout.inner_width {
            let step = ((rel_x - layout.inner_width) * 0.5).clamp(6.0, 28.0);
            field.scroll_x = (field.scroll_x + step).min(max_scroll);
            (
                field.scroll_x + layout.inner_width,
                field.scroll_x < max_scroll,
            )
        } else {
            (field.scroll_x + rel_x, false)
        };

        let char_idx = closest_char_for_x(&layout.char_x_offsets, target_x);
        field.set_cursor(char_idx, true);
        let caret_x = layout
            .char_x_offsets
            .get(field.cursor)
            .copied()
            .unwrap_or(0.0);
        field.scroll_x = compute_text_field_scroll_x(
            field.scroll_x,
            caret_x,
            text_w,
            layout.inner_width,
            TEXT_FIELD_CARET_W,
        );
        if let Some(cached) = self.field_layouts.get_mut(&id) {
            cached.scroll_x = field.scroll_x;
        }

        if out_of_bounds {
            self.schedule_drag_autoscroll(cx);
        } else {
            self.drag_scroll_token = self.drag_scroll_token.wrapping_add(1);
        }
        self.reset_caret_blink(cx);
        cx.notify();
    }

    fn schedule_drag_autoscroll(&mut self, cx: &mut Context<Self>) {
        self.drag_scroll_token = self.drag_scroll_token.wrapping_add(1);
        let token = self.drag_scroll_token;
        let timer = cx.background_executor().timer(Duration::from_millis(45));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |win, cx| {
                if win.drag_scroll_token != token || win.dragging_field.is_none() {
                    return;
                }
                let x = win.drag_last_x;
                win.drag_field_to_x(x, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn blur_active_field(&mut self, cx: &mut Context<Self>) {
        self.stop_field_drag();
        self.stop_caret_blink();
        if let Some(id) = self.active_field.take() {
            if let Some(f) = self.fields.get_mut(&id) {
                f.selection_anchor = None;
                f.scroll_x = 0.0;
            }
            self.commit_field(id, cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_dropdown(&mut self, id: DropdownId, cx: &mut Context<Self>) {
        self.blur_active_field(cx);
        if self.open_dropdown.as_ref() == Some(&id) {
            self.open_dropdown = None;
        } else {
            let is_font = id == DropdownId::FontFamily;
            self.open_dropdown = Some(id);
            if is_font {
                self.fields
                    .insert(FieldId::FontFilter, TextFieldState::default());
                self.active_field = Some(FieldId::FontFilter);
                self.reset_caret_blink(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if self.open_dropdown.take().is_some() {
            if self.active_field == Some(FieldId::FontFilter) {
                self.active_field = None;
                self.stop_field_drag();
                self.stop_caret_blink();
            }
            cx.notify();
        }
    }

    pub(super) fn commit_field(&mut self, id: FieldId, cx: &mut Context<Self>) {
        let value = self
            .fields
            .get(&id)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        match id {
            FieldId::FontFilter
            | FieldId::LspFilter
            | FieldId::PluginUrl
            | FieldId::PluginRef
            | FieldId::SecretsPassphrase
            | FieldId::SecretsFilter
            | FieldId::SecretHost
            | FieldId::SecretUser
            | FieldId::SecretPort
            | FieldId::SecretPassword
            | FieldId::SecretsNewPassphrase
            | FieldId::SecretsConfirmPassphrase => {}
            FieldId::TerminalShell => {
                apply_option_all_windows("terminal-shell", OptionValue::Str(value), cx);
            }
            FieldId::TerminalTerm => {
                let term = if value.is_empty() {
                    "xterm-256color".to_string()
                } else {
                    value
                };
                apply_option_all_windows("terminal-term", OptionValue::Str(term.clone()), cx);
                self.fields
                    .insert(FieldId::TerminalTerm, TextFieldState::new(term));
            }
            FieldId::TerminalScrollback => {
                if let Ok(lines) = value.parse::<i64>()
                    && (0..=1_000_000).contains(&lines)
                {
                    apply_option_all_windows("terminal-scrollback", OptionValue::Int(lines), cx);
                    self.status_note = None;
                } else {
                    self.status_note = Some(StatusNote::Info(
                        "Scrollback lines must be a number between 0 and 1,000,000".into(),
                    ));
                    let cur = cx.global::<Settings>().terminal_scrollback();
                    self.fields.insert(
                        FieldId::TerminalScrollback,
                        TextFieldState::new(cur.to_string()),
                    );
                }
            }
            FieldId::TerminalNotifyMinSeconds => {
                if let Ok(secs) = value.parse::<i64>()
                    && (0..=3_600).contains(&secs)
                {
                    apply_option_all_windows(
                        "terminal-notify-min-seconds",
                        OptionValue::Int(secs),
                        cx,
                    );
                    self.status_note = None;
                } else {
                    self.status_note = Some(StatusNote::Info(
                        "Notification minimum duration must be a number between 0 and 3,600 seconds"
                            .into(),
                    ));
                    let cur = cx.global::<Settings>().terminal_notify_min_seconds();
                    self.fields.insert(
                        FieldId::TerminalNotifyMinSeconds,
                        TextFieldState::new(cur.to_string()),
                    );
                }
            }
            FieldId::TerminalPassthroughKeys => {
                apply_option_all_windows("terminal-passthrough-keys", OptionValue::Str(value), cx);
            }
            FieldId::LspCommand => {
                if let Some(lang) = self.expanded_lsp.clone() {
                    let runtime = self.merged_lsp_runtime(cx);
                    let mut next = self.effective_lsp_config(&lang, runtime.get(&lang), cx);
                    let current_cmd = crate::lsp_catalog::effective_command(&lang, Some(&next));
                    if value != current_cmd {
                        next.command = (!value.is_empty()).then_some(value);
                        apply_lsp_all_windows(&lang, next, cx);
                        self.trigger_lsp_path_scan(cx);
                    }
                }
            }
            FieldId::PluginOption(key) => {
                apply_option_all_windows(&key, OptionValue::Str(value), cx);
                self.trigger_plugin_binary_scan(cx);
            }
            FieldId::MultiplexerHostname => {
                dispatch_multiplexer_command(
                    EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                        key: "device-name".into(),
                        value,
                    }),
                    cx,
                );
            }
            FieldId::MultiplexerLocalPort => {
                if let Ok(port) = value.parse::<u16>()
                    && port > 0
                {
                    dispatch_multiplexer_command(
                        EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                            key: "local-port".into(),
                            value: port.to_string(),
                        }),
                        cx,
                    );
                    self.status_note = None;
                } else {
                    self.status_note = Some(StatusNote::Info(
                        "Port must be a number between 1 and 65535".into(),
                    ));
                    let cur = self.current_multiplexer_config(cx).local_https_port;
                    self.fields.insert(
                        FieldId::MultiplexerLocalPort,
                        TextFieldState::new(cur.to_string()),
                    );
                }
            }
            FieldId::MultiplexerAllowlist => {
                dispatch_multiplexer_command(
                    EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                        key: "allowlist".into(),
                        value,
                    }),
                    cx,
                );
            }
            FieldId::MultiplexerControlUrl => {
                let url = if value.is_empty() {
                    "https://controlplane.tailscale.com".to_string()
                } else {
                    value
                };
                dispatch_multiplexer_command(
                    EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                        key: "control-url".into(),
                        value: url.clone(),
                    }),
                    cx,
                );
                self.fields
                    .insert(FieldId::MultiplexerControlUrl, TextFieldState::new(url));
            }
            FieldId::MultiplexerExcludePatterns => {
                dispatch_multiplexer_command(
                    EditorCommand::Multiplexer(crate::script::MultiplexerCmd::SetConfigField {
                        key: "exclude-patterns".into(),
                        value,
                    }),
                    cx,
                );
            }
            FieldId::MultiplexerAttachTarget | FieldId::MultiplexerAttachAlias => {}
        }
    }

    pub(super) fn submit_multiplexer_attach(&mut self, cx: &mut Context<Self>) {
        let target = self
            .fields
            .get(&FieldId::MultiplexerAttachTarget)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        if target.is_empty() {
            self.status_note = Some(StatusNote::Info(
                "Enter a macros+pair:// URI or https:// host URL".into(),
            ));
            cx.notify();
            return;
        }
        let alias_raw = self
            .fields
            .get(&FieldId::MultiplexerAttachAlias)
            .map(|f| f.text.trim().to_string())
            .unwrap_or_default();
        let alias_opt = (!alias_raw.is_empty()).then_some(alias_raw);

        if target.starts_with("macros+pair://") {
            dispatch_multiplexer_command(
                EditorCommand::Multiplexer(crate::script::MultiplexerCmd::Pair {
                    pair_uri: target,
                    alias: alias_opt,
                }),
                cx,
            );
            self.status_note = Some(StatusNote::Info("Pairing with remote host…".into()));
        } else {
            let alias = alias_opt
                .unwrap_or_else(|| crate::multiplexer::client::default_alias_for_url(&target));
            let note_alias = alias.clone();
            dispatch_multiplexer_command(
                EditorCommand::Multiplexer(crate::script::MultiplexerCmd::Connect {
                    alias,
                    url: target,
                    token: None,
                    fingerprint: None,
                    save: true,
                }),
                cx,
            );
            self.status_note = Some(StatusNote::ConnectingHost(note_alias));
        }
        self.fields
            .insert(FieldId::MultiplexerAttachTarget, TextFieldState::default());
        self.fields
            .insert(FieldId::MultiplexerAttachAlias, TextFieldState::default());
        self.active_field = None;
        cx.notify();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd_or_ctrl = if cfg!(target_os = "macos") {
            ks.modifiers.platform
        } else {
            ks.modifiers.control
        };

        // Close Settings window with Cmd-W / Ctrl-W.
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("w") {
            self.blur_active_field(cx);
            window.remove_window();
            cx.stop_propagation();
            return;
        }

        // Escape: dismiss dropdown -> blur field -> close window.
        if ks.key == "escape" {
            if self.open_dropdown.is_some() {
                self.close_dropdown(cx);
            } else if self.active_field.is_some() {
                self.blur_active_field(cx);
            } else {
                window.remove_window();
            }
            cx.stop_propagation();
            return;
        }

        let Some(field_id) = self.active_field.clone() else {
            return;
        };

        // Handle editing keys inside the active single-line input field.
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("v") {
            if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()) {
                self.fields
                    .entry(field_id.clone())
                    .or_default()
                    .insert_str(&clip);
                self.reset_caret_blink(cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("c") {
            if !is_masked_field(&field_id)
                && let Some(field) = self.fields.get(&field_id)
            {
                let text = field.selected_text().unwrap_or(&field.text).to_string();
                if !text.is_empty() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }
            cx.stop_propagation();
            return;
        }
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("x") {
            if !is_masked_field(&field_id)
                && let Some(field) = self.fields.get_mut(&field_id)
                && let Some(sel) = field.selected_text().map(str::to_string)
            {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(sel));
                field.delete_selection();
                self.reset_caret_blink(cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("a") {
            self.fields
                .entry(field_id.clone())
                .or_default()
                .select_all();
            self.reset_caret_blink(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if (ks.modifiers.control && ks.key.eq_ignore_ascii_case("u"))
            || (cmd_or_ctrl && ks.key == "backspace")
        {
            self.fields.entry(field_id.clone()).or_default().clear();
            self.reset_caret_blink(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }

        let shift = ks.modifiers.shift;
        match ks.key.as_str() {
            "backspace" => {
                self.fields.entry(field_id.clone()).or_default().backspace();
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "delete" => {
                self.fields.entry(field_id.clone()).or_default().delete();
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "left" => {
                let field = self.fields.entry(field_id.clone()).or_default();
                if cfg!(target_os = "macos") && ks.modifiers.platform {
                    field.move_home(shift);
                } else {
                    field.move_left(shift);
                }
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "right" => {
                let field = self.fields.entry(field_id.clone()).or_default();
                if cfg!(target_os = "macos") && ks.modifiers.platform {
                    field.move_end(shift);
                } else {
                    field.move_right(shift);
                }
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "home" => {
                self.fields
                    .entry(field_id.clone())
                    .or_default()
                    .move_home(shift);
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "end" => {
                self.fields
                    .entry(field_id.clone())
                    .or_default()
                    .move_end(shift);
                self.reset_caret_blink(cx);
                cx.notify();
                cx.stop_propagation();
            }
            "enter" => {
                if field_id == FieldId::MultiplexerAttachTarget
                    || field_id == FieldId::MultiplexerAttachAlias
                {
                    self.submit_multiplexer_attach(cx);
                } else if field_id == FieldId::PluginUrl || field_id == FieldId::PluginRef {
                    self.stage_git_plugin_from_fields(cx);
                } else if field_id == FieldId::SecretsPassphrase {
                    self.submit_secrets_unlock(cx);
                } else if field_id == FieldId::SecretHost
                    || field_id == FieldId::SecretUser
                    || field_id == FieldId::SecretPort
                    || field_id == FieldId::SecretPassword
                {
                    self.submit_secret_save(cx);
                } else if field_id == FieldId::SecretsNewPassphrase
                    || field_id == FieldId::SecretsConfirmPassphrase
                {
                    self.submit_change_passphrase(cx);
                } else if field_id == FieldId::FontFilter {
                    // Pick the first filtered font on Enter.
                    let q = self
                        .fields
                        .get(&FieldId::FontFilter)
                        .map(|f| f.text.to_ascii_lowercase())
                        .unwrap_or_default();
                    if let Some(first) = self
                        .installed_fonts
                        .iter()
                        .find(|name| q.is_empty() || name.to_ascii_lowercase().contains(&q))
                        .cloned()
                    {
                        apply_option_all_windows("font-family", OptionValue::Str(first), cx);
                        self.close_dropdown(cx);
                    }
                } else {
                    self.blur_active_field(cx);
                }
                cx.stop_propagation();
            }
            _ => {
                if !ks.modifiers.control
                    && !ks.modifiers.platform
                    && !ks.modifiers.alt
                    && let Some(ch) = ks.key_char.as_deref()
                    && !ch.is_empty()
                    && ch.chars().all(|c| !c.is_control())
                {
                    self.fields
                        .entry(field_id.clone())
                        .or_default()
                        .insert_str(ch);
                    self.reset_caret_blink(cx);
                    cx.notify();
                    cx.stop_propagation();
                }
            }
        }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_appearance = window.appearance();
        let settings = cx.global::<Settings>();
        let ui_font = settings.font();
        let glass = settings.liquid_glass();
        let title_bar_opacity = settings.title_bar_opacity();
        let uses_backdrop = crate::glass::uses_window_backdrop(glass, title_bar_opacity);
        let theme = cx.global::<Theme>();
        let raw_title_bar_bg = theme.title_bar_bg_for_active(window.is_window_active());
        let backdrop_dark = crate::glass::is_dark(theme.background());
        if self.last_glass != Some((uses_backdrop, backdrop_dark)) {
            crate::glass::apply_window_background(window, uses_backdrop, backdrop_dark);
            self.last_glass = Some((uses_backdrop, backdrop_dark));
        }
        let title_bar_bg = crate::glass::frame_bg(raw_title_bar_bg, glass, title_bar_opacity);
        let title_bar_fg = theme.title_bar_fg();
        let p = Palette::from_theme(theme, glass);

        let custom_title_bar = cfg!(any(target_os = "macos", target_os = "windows"));
        let title_bar = if custom_title_bar {
            let align_left = cfg!(target_os = "windows");
            #[allow(unused_mut)]
            let mut bar = div()
                .w_full()
                .h(px(40.))
                .flex_none()
                .relative()
                .bg(title_bar_bg)
                .border_b_1()
                .border_color(p.border)
                .text_color(title_bar_fg)
                .text_size(px(13.))
                .flex()
                .flex_row()
                .items_center()
                .when(align_left, |d| d.justify_start().pl(px(14.)))
                .when(!align_left, |d| d.justify_center())
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .window_control_area(gpui::WindowControlArea::Drag),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(
                            gpui::svg()
                                .path("icons/settings-2.svg")
                                .size(px(13.))
                                .text_color(p.accent),
                        )
                        .child("Settings"),
                );
            #[cfg(target_os = "windows")]
            {
                bar = bar.child(crate::workspace::caption_buttons(
                    window,
                    title_bar_fg,
                    window.is_window_active(),
                ));
            }
            let _ = window;
            Some(bar)
        } else {
            let _ = window;
            None
        };

        // Sidebar navigation + footer actions.
        let mut nav = div()
            .w(px(176.))
            .flex_none()
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .justify_between()
            .p(px(10.));

        let mut nav_items = div().flex().flex_col().gap(px(2.));
        if !custom_title_bar {
            nav_items = nav_items.child(
                div()
                    .px(px(10.))
                    .pb(px(10.))
                    .pt(px(4.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        gpui::svg()
                            .path("icons/settings-2.svg")
                            .size(px(15.))
                            .text_color(p.accent),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("Settings"),
                    ),
            );
        }

        for &tab in SettingsTab::ALL {
            let active = self.active_tab == tab;
            let item = div()
                .id(("settings-tab", tab as usize))
                .px(px(9.))
                .py(px(5.5))
                .rounded(px(5.))
                .text_size(px(12.))
                .cursor(gpui::CursorStyle::PointingHand)
                .when(active, |d| {
                    d.bg(p.active_bg)
                        .text_color(p.fg)
                        .font_weight(gpui::FontWeight::MEDIUM)
                })
                .when(!active, |d| {
                    d.text_color(p.fg_muted)
                        .hover(|s| s.bg(p.hover_bg).text_color(p.fg))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.blur_active_field(cx);
                    this.close_dropdown(cx);
                    if this.active_tab == SettingsTab::Secrets && tab != SettingsTab::Secrets {
                        this.clear_sensitive_secret_fields();
                    }
                    this.active_tab = tab;
                    this.status_note = None;
                    if tab == SettingsTab::Multiplexer {
                        this.load_multiplexer_field_buffers(cx);
                    } else if tab == SettingsTab::Terminal {
                        this.load_terminal_field_buffers(cx);
                    } else if tab == SettingsTab::Languages {
                        this.trigger_lsp_path_scan(cx);
                    } else if tab == SettingsTab::Mcp {
                        this.trigger_mcp_client_scan(cx);
                    } else if tab == SettingsTab::Secrets {
                        this.refresh_gpg_status(cx);
                        this.refresh_secrets_from_disk(cx);
                    } else if tab == SettingsTab::Plugins {
                        this.refresh_secrets_from_disk(cx);
                        this.trigger_plugin_binary_scan(cx);
                        if let Some(pid) = this.expanded_plugin.clone() {
                            this.sync_plugin_option_fields(&pid, cx);
                        }
                    }
                    cx.notify();
                }))
                .child(tab.label());
            nav_items = nav_items.child(item);
        }

        let has_gui_changes = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| s.saved.has_resettable_settings());

        let footer = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .pt(px(10.))
            .border_t_1()
            .border_color(p.border)
            .child(
                div()
                    .id("settings-open-init-scm")
                    .px(px(8.))
                    .py(px(5.5))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.control_bg)
                    .hover(|s| s.bg(p.hover_bg))
                    .text_size(px(11.5))
                    .text_color(p.fg)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.blur_active_field(cx);
                        open_init_scm_in_workspace(cx);
                    }))
                    .child(
                        gpui::svg()
                            .path("icons/file-code.svg")
                            .size(px(12.))
                            .text_color(p.fg_muted),
                    )
                    .child("Open init.scm"),
            )
            .when(has_gui_changes, |col| {
                col.child(
                    div()
                        .id("settings-reset-all")
                        .px(px(8.))
                        .py(px(4.5))
                        .rounded(px(5.))
                        .text_size(px(11.))
                        .text_color(p.fg_muted)
                        .hover(|s| s.bg(p.hover_bg).text_color(p.fg))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.blur_active_field(cx);
                            this.close_dropdown(cx);
                            reset_all_gui_settings(cx);
                            this.load_multiplexer_field_buffers(cx);
                            this.load_terminal_field_buffers(cx);
                            if let Some(lang) = this.expanded_lsp.clone() {
                                let def_cmd = crate::lsp_catalog::effective_command(&lang, None);
                                this.fields
                                    .insert(FieldId::LspCommand, TextFieldState::new(def_cmd));
                            }
                            if let Some(pid) = this.expanded_plugin.clone() {
                                this.sync_plugin_option_fields(&pid, cx);
                            }
                            if this.active_tab == SettingsTab::Languages {
                                this.trigger_lsp_path_scan(cx);
                            } else if this.active_tab == SettingsTab::Plugins {
                                this.trigger_plugin_binary_scan(cx);
                            }
                            if !this.mcp_client_states.is_empty() {
                                this.refresh_mcp_client_statuses(cx);
                            }
                            this.status_note =
                                Some(StatusNote::Info("GUI settings reset to defaults".into()));
                            cx.notify();
                        }))
                        .child("Reset GUI defaults"),
                )
            })
            .child(
                div()
                    .px(px(3.))
                    .text_size(px(10.))
                    .text_color(p.fg_dim)
                    .child("init.scm runs after GUI settings and can override them."),
            );

        nav = nav.child(nav_items).child(footer);

        // Auto-clear transient Server connection/startup banners once the live
        // snapshot moves past the pending state (connected, errored, or stopped).
        if let Some(note) = &self.status_note {
            let clear = match note {
                StatusNote::ConnectingHost(alias) => {
                    let snap = self.current_multiplexer_snapshot(cx);
                    match snap.connected_hosts.iter().find(|h| &h.alias == alias) {
                        None => true,
                        Some(h) => h.connected || !h.last_error.is_empty(),
                    }
                }
                StatusNote::StartingServer => {
                    let snap = self.current_multiplexer_snapshot(cx);
                    !snap.host_active || snap.host_state != "connecting"
                }
                StatusNote::Info(_) => false,
            };
            if clear {
                self.status_note = None;
            }
        }

        // Main scrollable content area for the selected tab.
        let tab_body = match self.active_tab {
            SettingsTab::General => self.render_general_tab(&p, cx),
            SettingsTab::Appearance => self.render_appearance_tab(&p, cx),
            SettingsTab::Editing => self.render_editing_tab(&p, cx),
            SettingsTab::Terminal => self.render_terminal_tab(&p, cx),
            SettingsTab::Languages => self.render_languages_tab(&p, cx),
            SettingsTab::Plugins => self.render_plugins_tab(&p, cx),
            SettingsTab::Secrets => self.render_secrets_tab(&p, cx),
            SettingsTab::Mcp => self.render_mcp_tab(&p, cx),
            SettingsTab::Multiplexer => self.render_multiplexer_tab(&p, cx),
        };

        let header = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pb(px(11.))
            .child(
                div()
                    .text_size(px(15.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child(self.active_tab.label()),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.fg_muted)
                    .child(self.active_tab.subtitle()),
            );

        let content = div()
            .id("settings-content-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.bg)
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .px(px(18.))
            .py(px(14.))
            .flex()
            .flex_col()
            .child(header)
            .when_some(
                self.status_note.as_ref().map(StatusNote::text),
                |d, note| {
                    d.child(
                        div()
                            .mb(px(10.))
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(5.))
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(p.accent.opacity(0.5))
                            .text_size(px(11.5))
                            .text_color(p.fg)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().child(note))
                            .child(
                                div()
                                    .id("settings-dismiss-status")
                                    .flex_none()
                                    .p(px(2.))
                                    .rounded(px(4.))
                                    .hover(|s| s.bg(p.hover_bg))
                                    .cursor(gpui::CursorStyle::PointingHand)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.status_note = None;
                                        cx.notify();
                                    }))
                                    .child(
                                        gpui::svg()
                                            .path("icons/x.svg")
                                            .size(px(12.))
                                            .text_color(p.fg_muted),
                                    ),
                            ),
                    )
                },
            )
            .child(tab_body);

        let body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .child(nav)
            .child(content);

        let mut root = div()
            .id("settings-window-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.blur_active_field(cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                if this.dragging_field.is_none() {
                    return;
                }
                if ev.pressed_button != Some(gpui::MouseButton::Left) {
                    this.stop_field_drag();
                    return;
                }
                this.drag_field_to_x(f32::from(ev.position.x), cx);
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.stop_field_drag();
                }),
            )
            .relative()
            .size_full()
            .bg(if uses_backdrop {
                gpui::transparent_black()
            } else {
                p.bg
            })
            .text_color(p.fg)
            .font(ui_font)
            .flex()
            .flex_col()
            .when_some(title_bar, |d, bar| d.child(bar))
            .child(body);

        // Transparent backdrop behind any open dropdown so stray clicks dismiss it.
        if self.open_dropdown.is_some() {
            root = root.child(div().occlude().absolute().inset_0().on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_dropdown(cx);
                    cx.stop_propagation();
                }),
            ));
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::broadcast::load_theme_across_editors;
    use super::*;
    use crate::gui_settings::GuiSettings;
    use crate::multiplexer::config::save_config as save_multiplexer_config;
    use crate::workspace::Workspace;
    use gpui::TestAppContext;
    use std::time::Duration;

    #[test]
    fn text_field_state_utf8_editing() {
        let mut f = TextFieldState::new("héllo");
        assert_eq!(f.cursor, 5);
        f.move_left(false);
        f.move_left(false);
        f.insert_str("★");
        assert_eq!(f.text, "hél★lo");
        f.backspace();
        assert_eq!(f.text, "héllo");
        f.move_home(false);
        f.delete();
        assert_eq!(f.text, "éllo");
        f.move_end(false);
        f.insert_str("!\nignored\u{2028}");
        assert_eq!(f.text, "éllo!ignored");
        let seeded = TextFieldState::new("zone-123\r\n");
        assert_eq!(seeded.text, "zone-123");
        assert_eq!(seeded.cursor, 8);
        f.clear();
        assert_eq!(f.text, "");
        assert_eq!(f.cursor, 0);
    }

    #[test]
    fn text_field_selection_and_replacement() {
        let mut f = TextFieldState::new("alpha beta");
        f.move_home(false);
        f.move_right(true);
        f.move_right(true);
        f.move_right(true);
        f.move_right(true);
        f.move_right(true);
        assert_eq!(f.selection_range(), Some((0, 5)));
        assert_eq!(f.selected_text(), Some("alpha"));

        // Non-shift left collapses selection to its start.
        f.move_left(false);
        assert_eq!(f.cursor, 0);
        assert_eq!(f.selection_range(), None);

        // Select all and replace by typing.
        f.select_all();
        assert_eq!(f.selected_text(), Some("alpha beta"));
        f.insert_str("gamma");
        assert_eq!(f.text, "gamma");
        assert_eq!(f.cursor, 5);
        assert_eq!(f.selection_range(), None);

        // Shift-left then backspace deletes selected suffix.
        f.move_left(true);
        f.move_left(true);
        assert_eq!(f.selected_text(), Some("ma"));
        f.backspace();
        assert_eq!(f.text, "gam");
        assert_eq!(f.cursor, 3);
    }

    #[test]
    fn text_field_horizontal_scroll_follows_caret() {
        // Text narrower than viewport: always 0.
        assert_eq!(
            compute_text_field_scroll_x(20.0, 50.0, 80.0, 100.0, 1.5),
            0.0
        );

        // Text wider than viewport (300px in 100px viewport):
        // Caret at end (300px) scrolls to reveal right edge + caret width.
        let s = compute_text_field_scroll_x(0.0, 300.0, 300.0, 100.0, 1.5);
        assert!((s - 201.5).abs() < 1e-4, "expected 201.5, got {s}");

        // Moving caret slightly left within visible window [201.5, 301.5] keeps scroll steady.
        let s2 = compute_text_field_scroll_x(s, 250.0, 300.0, 100.0, 1.5);
        assert!((s2 - s).abs() < 1e-4);

        // Moving caret past left edge (e.g. 180px) scrolls left to 180px.
        let s3 = compute_text_field_scroll_x(s2, 180.0, 300.0, 100.0, 1.5);
        assert!((s3 - 180.0).abs() < 1e-4);

        // Moving caret to start (0px) returns scroll to 0.
        let s4 = compute_text_field_scroll_x(s3, 0.0, 300.0, 100.0, 1.5);
        assert_eq!(s4, 0.0);

        // Shrinking text clamps scroll to new max_scroll.
        let s5 = compute_text_field_scroll_x(200.0, 120.0, 120.0, 100.0, 1.5);
        assert!((s5 - 21.5).abs() < 1e-4, "expected 21.5, got {s5}");
    }

    #[test]
    fn closest_char_for_x_snaps_to_nearest_boundary() {
        let offsets = [0.0, 10.0, 20.0, 30.0];
        assert_eq!(closest_char_for_x(&offsets, -5.0), 0);
        assert_eq!(closest_char_for_x(&offsets, 0.0), 0);
        assert_eq!(closest_char_for_x(&offsets, 4.9), 0);
        assert_eq!(closest_char_for_x(&offsets, 5.1), 1);
        assert_eq!(closest_char_for_x(&offsets, 19.0), 2);
        assert_eq!(closest_char_for_x(&offsets, 28.0), 3);
        assert_eq!(closest_char_for_x(&offsets, 100.0), 3);
    }

    #[gpui::test]
    fn gui_settings_apply_before_init_scm_and_track_overrides(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // 1. Apply bundled core + init defaults (minimal subset).
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
        })
        .unwrap();

        // Snapshot built-in defaults.
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            let theme = cx
                .global::<Theme>()
                .active_name()
                .unwrap_or("macros-dark")
                .to_string();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
                s.builtin_theme = theme;
            });
        });

        // 2. Apply GUI settings (middle layer).
        let mut gui = GuiSettings {
            editing_mode: Some(EditingMode::Helix),
            theme: Some("macros-light".into()),
            ..Default::default()
        };
        gui.set_option("font-size", &OptionValue::Float(17.0));
        gui.set_option("tab-width", &OptionValue::Int(2));
        ws.update(cx, |w, _, cx| w.apply_gui_settings(&gui, true, cx))
            .unwrap();

        // Verify GUI settings took effect before init.scm.
        ws.read_with(cx, |w, cx| {
            assert_eq!(w.editor().read(cx).editing_mode(), EditingMode::Helix);
            assert_eq!(cx.global::<Settings>().font_size(), 17.0);
            assert_eq!(cx.global::<Settings>().tab_width(), 2);
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));
        })
        .unwrap();

        // 3. Evaluate user init.scm (top layer) overriding font-size and editing mode,
        //    leaving tab-width and theme at their GUI values.
        let user_init = r#"
            (set-option "font-size" 19)
            (evil-mode)
        "#;
        ws.update(cx, |w, _, cx| {
            w.eval_user_config(user_init, Duration::from_secs(5), cx);
        })
        .unwrap();

        ws.read_with(cx, |w, cx| {
            // Overridden by init.scm:
            assert_eq!(w.editor().read(cx).editing_mode(), EditingMode::Evil);
            assert_eq!(cx.global::<Settings>().font_size(), 19.0);
            // Preserved from GUI settings:
            assert_eq!(cx.global::<Settings>().tab_width(), 2);
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));

            // Override tracking matches exactly what init.scm touched:
            let state = cx.global::<GuiSettingsState>();
            assert!(state.is_option_overridden("font-size"));
            assert!(state.is_editing_mode_overridden());
            assert!(!state.is_option_overridden("tab-width"));
            assert!(!state.is_theme_overridden());
        })
        .unwrap();
    }

    #[gpui::test]
    fn settings_broadcast_applies_to_all_open_workspace_windows(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let w1 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        let w2 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Switch editing mode -> both windows should immediately switch to Evil, then Helix, then Emacs.
        cx.update(|cx| apply_editing_mode_all_windows(EditingMode::Evil, cx));
        assert_eq!(
            w1.read_with(cx, |w, cx| w.editor().read(cx).editing_mode())
                .unwrap(),
            EditingMode::Evil
        );
        assert_eq!(
            w2.read_with(cx, |w, cx| w.editor().read(cx).editing_mode())
                .unwrap(),
            EditingMode::Evil
        );

        cx.update(|cx| apply_editing_mode_all_windows(EditingMode::Helix, cx));
        assert_eq!(
            w1.read_with(cx, |w, cx| w.editor().read(cx).editing_mode())
                .unwrap(),
            EditingMode::Helix
        );
        assert_eq!(
            w2.read_with(cx, |w, cx| w.editor().read(cx).editing_mode())
                .unwrap(),
            EditingMode::Helix
        );

        // Apply font option -> updates global and syncs both windows.
        cx.update(|cx| apply_option_all_windows("font-size", OptionValue::Float(18.0), cx));
        cx.update(|cx| {
            assert_eq!(cx.global::<Settings>().font_size(), 18.0);
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_modified("font-size")
            );
        });

        // Apply theme -> updates Theme global for all windows.
        cx.update(|cx| apply_theme_all_windows("macros-light".into(), cx));
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));
        });

        // Clean up sandbox settings file created in test temp dir.
        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn multiplexer_init_scm_override_wins_even_when_equal_to_default(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        // Save local-https to multiplexer config.json.
        let state_dir = multiplexer_state_dir();
        let disk_cfg = SavedMultiplexerConfig {
            transport: TransportMode::LocalHttps,
            ..Default::default()
        };
        save_multiplexer_config(&state_dir, &disk_cfg).unwrap();

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Without init.scm override, effective config uses config.json (LocalHttps).
        let eff_before = ws
            .read_with(cx, |w, cx| {
                w.editor().read(cx).effective_multiplexer_config(cx)
            })
            .unwrap();
        assert_eq!(eff_before.transport, TransportMode::LocalHttps);

        // init.scm explicitly sets multiplexer-transport back to the default ("tailscale").
        ws.update(cx, |w, _, cx| {
            w.eval_user_config(
                r#"(set-option "multiplexer-transport" "tailscale")"#,
                Duration::from_secs(5),
                cx,
            );
        })
        .unwrap();

        let eff_after = ws
            .read_with(cx, |w, cx| {
                w.editor().read(cx).effective_multiplexer_config(cx)
            })
            .unwrap();
        assert_eq!(eff_after.transport, TransportMode::Tailnet);
    }

    #[gpui::test]
    fn open_settings_window_while_workspace_window_is_on_stack_does_not_panic(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Simulate triggering `open_settings_window` directly while `ws` is on
        // the GPUI window stack (the exact scenario that used to panic with
        // "attempted to read a window that is already on the stack").
        ws.update(cx, |_ws, _window, cx| {
            open_settings_window(cx);
        })
        .unwrap();

        // Calling it a second time should focus the existing singleton window.
        cx.update(open_settings_window);
    }

    #[gpui::test]
    fn appearance_mode_and_system_theme_switching(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let _ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Switch to Light mode -> loads macros-light immediately.
        cx.update(|cx| {
            apply_theme_mode_all_windows(ThemeMode::Light, WindowAppearance::Dark, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));
            assert_eq!(
                cx.global::<GuiSettingsState>().saved.theme_mode,
                Some(ThemeMode::Light)
            );
        });

        // While locked to Light mode, OS appearance flips do NOT override the theme.
        cx.update(|cx| sync_system_theme_all_windows(WindowAppearance::Dark, cx));
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));
        });

        // Switch to System mode while OS is Dark -> loads dark_theme (macros-dark).
        cx.update(|cx| {
            apply_theme_mode_all_windows(ThemeMode::System, WindowAppearance::Dark, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
        });

        // Changing light_theme while OS is Dark persists it without clobbering active dark theme.
        cx.update(|cx| {
            apply_light_theme_all_windows("macros-light".into(), WindowAppearance::Dark, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
            assert_eq!(
                cx.global::<GuiSettingsState>().saved.light_theme.as_deref(),
                Some("macros-light")
            );
        });

        // OS switches to Light -> System mode automatically activates light_theme.
        cx.update(|cx| sync_system_theme_all_windows(WindowAppearance::Light, cx));
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-light"));
        });

        // OS switches back to Dark -> System mode activates dark_theme again.
        cx.update(|cx| sync_system_theme_all_windows(WindowAppearance::VibrantDark, cx));
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
        });

        // If init.scm overrode the theme, OS appearance changes do not clobber it.
        cx.update(|cx| {
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.user_overrides.theme = true;
            });
            sync_system_theme_all_windows(WindowAppearance::Light, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
        });

        // Resetting appearance mode clears theme_mode and restores builtin default.
        cx.update(|cx| {
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.user_overrides.theme = false;
            });
            reset_theme_mode_all_windows(WindowAppearance::Light, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<GuiSettingsState>().saved.theme_mode, None);
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
        });

        // Resetting a legacy light `theme` clears it and falls back to builtin dark.
        cx.update(|cx| {
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.saved = GuiSettings {
                    theme: Some("macros-light".into()),
                    ..Default::default()
                };
            });
            load_theme_across_editors("macros-light", cx);
            reset_light_theme_all_windows(WindowAppearance::Dark, cx);
        });
        cx.update(|cx| {
            assert_eq!(cx.global::<GuiSettingsState>().saved.theme, None);
            assert_eq!(cx.global::<Theme>().active_name(), Some("macros-dark"));
        });

        // Opening the Settings window on the Appearance tab in System mode does not panic.
        cx.update(|cx| {
            apply_theme_mode_all_windows(ThemeMode::System, WindowAppearance::Light, cx);
            open_settings_window_tab(SettingsTab::Appearance, cx);
        });
        cx.run_until_parked();

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn global_text_scale_syncs_appearance_settings_and_other_windows(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let w1 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        let w2 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        w1.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
        })
        .unwrap();
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
            });
            open_settings_window_tab(SettingsTab::Appearance, cx);
        });
        cx.run_until_parked();

        let (base_fs, base_lh) = cx.update(|cx| {
            let s = cx.global::<Settings>();
            (s.font_size(), s.line_height())
        });

        // Running global-text-scale-increase inside w1 updates Settings,
        // persists to GuiSettingsState, syncs w2, and does not double-borrow w1.
        w1.update(cx, |w, _, cx| {
            w.eval("(global-text-scale-increase)", cx);
        })
        .unwrap();
        cx.update(|cx| {
            assert_eq!(cx.global::<Settings>().font_size(), base_fs + 1.0);
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_modified("font-size")
            );
        });
        let _ = w2;

        // Reset restores builtin font-size & line-height and clears saved overrides.
        w1.update(cx, |w, _, cx| {
            w.eval("(global-text-scale-reset)", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.font_size(), base_fs);
            assert_eq!(s.line_height(), base_lh);
            let gs = cx.global::<GuiSettingsState>();
            assert!(!gs.is_option_modified("font-size"));
            assert!(!gs.is_option_modified("line-height"));
        });

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn mode_line_position_is_always_top_or_bottom_and_syncs_settings(cx: &mut TestAppContext) {
        use crate::settings::ModeLinePosition;

        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
        })
        .unwrap();
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
            });
        });

        // Default is Top (buffer header shown, bottom mode line hidden).
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
            assert!(s.buffer_header());
            assert!(!s.mode_line());
        });

        // Switching to Bottom via Settings updates Settings and persists modification.
        cx.update(|cx| {
            apply_option_all_windows("mode-line-position", OptionValue::Str("bottom".into()), cx);
        });
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
            assert!(!s.buffer_header());
            assert!(s.mode_line());
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_modified("mode-line-position")
            );
        });

        // Opening Appearance settings renders cleanly in Bottom state.
        cx.update(|cx| open_settings_window_tab(SettingsTab::Appearance, cx));
        cx.run_until_parked();

        // Reset restores Top and clears the GUI modification.
        cx.update(|cx| reset_option_all_windows("mode-line-position", cx));
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
            assert!(s.buffer_header());
            assert!(!s.mode_line());
            assert!(
                !cx.global::<GuiSettingsState>()
                    .is_option_modified("mode-line-position")
            );
        });

        // Toggle commands always flip between Top and Bottom, never hiding both.
        ws.update(cx, |w, _, cx| {
            w.eval("(toggle-mode-line-position)", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
            assert_ne!(s.buffer_header(), s.mode_line());
        });
        ws.update(cx, |w, _, cx| {
            w.eval("(buffer-header-mode)", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Top);
            assert_ne!(s.buffer_header(), s.mode_line());
        });
        ws.update(cx, |w, _, cx| {
            w.eval("(mode-line-mode)", cx);
        })
        .unwrap();
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
            assert_ne!(s.buffer_header(), s.mode_line());
        });

        // Legacy user init.scm setting marks `mode-line-position` as overridden.
        ws.update(cx, |w, _, cx| {
            w.eval_user_config(r#"(set-option "mode-line" #t)"#, Duration::from_secs(5), cx);
        })
        .unwrap();
        cx.update(|cx| {
            let s = cx.global::<Settings>();
            assert_eq!(s.mode_line_position(), ModeLinePosition::Bottom);
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_overridden("mode-line-position")
            );
        });

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn restore_last_opened_files_defaults_off_and_syncs_settings_and_session(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
            for src in crate::runtime::script_with_deps("session") {
                w.eval(src, cx);
            }
            w.mark_config_loaded(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
            });
        });

        // Default is off.
        cx.update(|cx| {
            assert!(!cx.global::<Settings>().restore_last_opened_files());
            assert!(
                !cx.global::<GuiSettingsState>()
                    .is_option_modified("restore-last-opened-files")
            );
        });

        // Opening General settings renders cleanly with the toggle off.
        cx.update(|cx| open_settings_window_tab(SettingsTab::General, cx));
        cx.run_until_parked();

        // Toggling on via Settings persists and syncs to Settings + Scheme.
        cx.update(|cx| {
            apply_option_all_windows("restore-last-opened-files", OptionValue::Bool(true), cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.global::<Settings>().restore_last_opened_files());
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_modified("restore-last-opened-files")
            );
        });

        // Resetting restores built-in default (off) and clears GUI modification.
        cx.update(|cx| reset_option_all_windows("restore-last-opened-files", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!cx.global::<Settings>().restore_last_opened_files());
            assert!(
                !cx.global::<GuiSettingsState>()
                    .is_option_modified("restore-last-opened-files")
            );
        });

        // User init.scm calling `(desktop-save-mode #t)` enables it and marks it overridden.
        ws.update(cx, |w, _, cx| {
            w.eval_user_config("(desktop-save-mode #t)", Duration::from_secs(5), cx);
        })
        .unwrap();
        cx.update(|cx| {
            assert!(cx.global::<Settings>().restore_last_opened_files());
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_overridden("restore-last-opened-files")
            );
        });

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn show_welcome_screen_defaults_on_and_startup_buffer_defaults_empty(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
            w.mark_config_loaded(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
            });
        });

        // Defaults: welcome screen on, default buffer empty.
        cx.update(|cx| {
            assert!(cx.global::<Settings>().show_welcome_screen());
            assert_eq!(cx.global::<Settings>().startup_buffer(), "empty");
            assert!(
                !cx.global::<GuiSettingsState>()
                    .is_option_modified("show-welcome-screen")
            );
        });

        // Opening General settings renders cleanly.
        cx.update(|cx| open_settings_window_tab(SettingsTab::General, cx));
        cx.run_until_parked();

        // Toggling off via Settings updates Settings and marks modified.
        cx.update(|cx| {
            apply_option_all_windows("show-welcome-screen", OptionValue::Bool(false), cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!cx.global::<Settings>().show_welcome_screen());
            assert!(
                cx.global::<GuiSettingsState>()
                    .is_option_modified("show-welcome-screen")
            );
        });

        // Resetting restores built-in default (on).
        cx.update(|cx| reset_option_all_windows("show-welcome-screen", cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.global::<Settings>().show_welcome_screen());
            assert!(
                !cx.global::<GuiSettingsState>()
                    .is_option_modified("show-welcome-screen")
            );
        });

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn save_option_from_scheme_persists_and_warns_on_init_override(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
            w.mark_config_loaded(cx);
        })
        .unwrap();
        cx.update(|cx| {
            let opts = cx.global::<Settings>().snapshot();
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.builtin_options = opts;
            });
        });

        // Calling `(save-option ...)` from Scheme persists into `GuiSettingsState`.
        ws.update(cx, |w, _, cx| {
            w.eval(r#"(save-option "show-welcome-screen" #f)"#, cx);
            w.eval(r#"(save-option "startup-buffer" "terminal")"#, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!cx.global::<Settings>().show_welcome_screen());
            assert_eq!(cx.global::<Settings>().startup_buffer(), "terminal");
            let state = cx.global::<GuiSettingsState>();
            assert!(state.is_option_modified("show-welcome-screen"));
            assert!(state.is_option_modified("startup-buffer"));
            assert_eq!(
                state.saved.options.get("show-welcome-screen"),
                Some(&serde_json::Value::Bool(false))
            );
            assert_eq!(
                state.saved.options.get("startup-buffer"),
                Some(&serde_json::Value::String("terminal".to_string()))
            );
        });

        // When `init.scm` overrides the option, `save-option` echoes an override note.
        cx.update(|cx| {
            cx.update_global::<GuiSettingsState, _>(|s, _| {
                s.user_overrides
                    .options
                    .insert("show-welcome-screen".to_string());
            });
        });
        ws.update(cx, |w, _, cx| {
            w.eval(r#"(save-option "show-welcome-screen" #t)"#, cx);
        })
        .unwrap();
        cx.run_until_parked();
        ws.read_with(cx, |w, cx| {
            let status = w.editor().read(cx).status.clone();
            assert!(
                status.contains("overridden by init.scm"),
                "expected init.scm override note, got: {status:?}"
            );
        })
        .unwrap();

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn secrets_sync_bidirectionally_between_editors_and_settings_vault(cx: &mut TestAppContext) {
        if crate::authinfo::check_gpg_available("").is_err() {
            eprintln!("gpg not installed; skipping");
            return;
        }
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);
        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
            cx.set_global(crate::authinfo::SecretsVault::default());
        });

        let dir = std::env::temp_dir().join(format!(
            "macros-settings-secrets-sync-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let authinfo_file = dir.join("authinfo.gpg");
        let authinfo_str = authinfo_file.to_string_lossy().to_string();

        let w1 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        let w2 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        for w in [&w1, &w2] {
            w.update(cx, |w, _, cx| {
                for src in crate::runtime::script_with_deps("secrets") {
                    w.eval(src, cx);
                }
            })
            .unwrap();
        }
        cx.update(|cx| {
            apply_option_all_windows("authinfo-file", OptionValue::Str(authinfo_str.clone()), cx);
            open_settings_window_tab(SettingsTab::Secrets, cx);
        });
        cx.run_until_parked();

        // 1. Unlock and save secret #1 from Editor 1 -> Settings SecretsVault and
        //    Editor 2 immediately see it.
        let unlock_and_save_1 = format!(
            r#"(begin
                 (authinfo-unlock {} "" "master-pass")
                 (authinfo-save "api.first.com" "alice" "" "tok-1"))"#,
            crate::script::steel_quote(&authinfo_str),
        );
        w1.update(cx, |w, _, cx| w.eval(&unlock_and_save_1, cx))
            .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            let vault = cx.global::<crate::authinfo::SecretsVault>();
            assert!(
                vault.is_unlocked(),
                "unlocking in editor must unlock Settings vault"
            );
            assert_eq!(vault.entries().len(), 1);
            assert_eq!(vault.entries()[0].host, "api.first.com");
        });
        let w2_got_1 = w2
            .read_with(cx, |w, cx| {
                w.editor()
                    .read(cx)
                    .script_eval_value(r#"(secret-lookup "api.first.com" "alice")"#)
            })
            .unwrap();
        assert_eq!(w2_got_1.as_deref(), Some(r#""tok-1""#));

        // 2. Save secret #2 from Editor 1 -> Settings vault must show BOTH secrets!
        w1.update(cx, |w, _, cx| {
            w.eval(
                r#"(authinfo-save "api.second.com" "bob" "443" "tok-2")"#,
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            let vault = cx.global::<crate::authinfo::SecretsVault>();
            let hosts: Vec<String> = vault.entries().into_iter().map(|e| e.host).collect();
            assert_eq!(hosts, vec!["api.first.com", "api.second.com"]);
        });

        // 3. Save secret #3 from Settings vault and broadcast -> all 3 secrets
        //    exist in Settings, Editor 1, Editor 2, AND a newly opened Editor 3.
        cx.update(|cx| {
            cx.update_global::<crate::authinfo::SecretsVault, _>(|state, _| {
                state
                    .vault
                    .as_mut()
                    .unwrap()
                    .upsert_and_save("api.third.com", "carol", "", "tok-3")
                    .unwrap();
            });
            let sync = cx
                .global::<crate::authinfo::SecretsVault>()
                .sync_snapshot()
                .unwrap();
            sync_authinfo_all_windows_except(sync, None, cx);
        });
        cx.run_until_parked();

        let w3 = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        w3.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("secrets") {
                w.eval(src, cx);
            }
        })
        .unwrap();
        cx.run_until_parked();

        for w in [&w1, &w2, &w3] {
            let got = w
                .read_with(cx, |w, cx| {
                    w.editor()
                        .read(cx)
                        .script_eval_value(r#"(secret-lookup "api.third.com" "carol")"#)
                })
                .unwrap();
            assert_eq!(got.as_deref(), Some(r#""tok-3""#));
        }
        let w3_got_1 = w3
            .read_with(cx, |w, cx| {
                w.editor()
                    .read(cx)
                    .script_eval_value(r#"(secret-lookup "api.first.com" "alice")"#)
            })
            .unwrap();
        assert_eq!(w3_got_1.as_deref(), Some(r#""tok-1""#));

        // 4. Session-only remembered secret in Editor 1 appears in Settings
        //    vault's session_entries and syncs to Editor 2.
        w1.update(cx, |w, _, cx| {
            w.eval(
                r#"(authinfo-remember "session.only.com" "temp" "" "ephemeral-pw")"#,
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            let vault = cx.global::<crate::authinfo::SecretsVault>();
            assert_eq!(vault.entries().len(), 3);
            assert_eq!(vault.session_entries().len(), 1);
            assert_eq!(vault.session_entries()[0].host, "session.only.com");
        });
        let w2_sess = w2
            .read_with(cx, |w, cx| {
                w.editor()
                    .read(cx)
                    .script_eval_value(r#"(secret-lookup "session.only.com" "temp")"#)
            })
            .unwrap();
        assert_eq!(w2_sess.as_deref(), Some(r#""ephemeral-pw""#));

        // 5. Locking from Editor 1 immediately locks Settings vault AND Editor 2.
        w1.update(cx, |w, _, cx| w.eval("(authinfo-lock)", cx))
            .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            let vault = cx.global::<crate::authinfo::SecretsVault>();
            assert!(!vault.is_unlocked());
            assert!(vault.entries().is_empty());
            assert!(vault.session_entries().is_empty());
        });
        let w2_after_lock = w2
            .read_with(cx, |w, cx| {
                w.editor()
                    .read(cx)
                    .script_eval_value(r#"(secret-lookup "api.first.com" "alice")"#)
            })
            .unwrap();
        assert_eq!(w2_after_lock.as_deref(), Some("#f"));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn reset_all_gui_settings_preserves_plugins_and_resets_plugin_opts_and_lsp(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);

        let installed = crate::plugins::SavedPlugin {
            id: "my-plugin".into(),
            source: PluginSource::Local {
                path: "/tmp/my-plugin".into(),
            },
            enabled: true,
            entry: None,
        };

        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            let mut gs = GuiSettingsState::default();
            gs.saved.plugins.push(installed.clone());
            cx.set_global(gs);
            let mut reg = crate::plugins::PluginRegistry::default();
            reg.option_defaults
                .insert("my-plugin-mode".into(), OptionValue::Str("fast".into()));
            cx.set_global(reg);
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
            for src in crate::runtime::script_with_deps("lsp") {
                w.eval(src, cx);
            }
        })
        .unwrap();

        cx.update(|cx| {
            // Only plugins installed -> nothing resettable yet.
            assert!(
                !cx.global::<GuiSettingsState>()
                    .saved
                    .has_resettable_settings()
            );

            // Customize a plugin option and an LSP server.
            apply_option_all_windows("my-plugin-mode", OptionValue::Str("slow".into()), cx);
            apply_lsp_all_windows(
                "rust",
                crate::gui_settings::SavedLspConfig {
                    enabled: true,
                    command: Some("rust-analyzer --custom".into()),
                    format_on_save: true,
                    inlay_hints: true,
                    code_lens: false,
                    semantic_tokens: false,
                },
                cx,
            );
            assert!(
                cx.global::<GuiSettingsState>()
                    .saved
                    .has_resettable_settings()
            );
            assert!(matches!(
                cx.global::<Settings>().get_raw("my-plugin-mode"),
                Some(OptionValue::Str(s)) if s == "slow"
            ));
        });
        cx.run_until_parked();

        // Reset GUI defaults: plugin option returns to registry default, LSP
        // resets in live editor, and installed plugins remain intact.
        cx.update(reset_all_gui_settings);
        cx.run_until_parked();

        cx.update(|cx| {
            let gs = cx.global::<GuiSettingsState>();
            assert!(!gs.saved.has_resettable_settings());
            assert_eq!(gs.saved.plugins, vec![installed]);
            assert!(gs.saved.lsp_languages.is_empty());
            assert!(gs.saved.options.is_empty());
            assert!(matches!(
                cx.global::<Settings>().get_raw("my-plugin-mode"),
                Some(OptionValue::Str(s)) if s == "fast"
            ));
        });

        let rust_cmd = ws
            .read_with(cx, |w, cx| {
                w.editor()
                    .read(cx)
                    .lsp_status_snapshot()
                    .get("rust")
                    .map(|s| s.command.clone())
                    .unwrap_or_default()
            })
            .unwrap();
        assert!(
            rust_cmd.is_empty(),
            "expected rust LSP command to be cleared on reset, got {rust_cmd:?}"
        );

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn lsp_command_blur_preserves_runtime_enabled_and_skips_noop_save(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);

        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let ws = cx.add_window(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        ws.update(cx, |w, _, cx| {
            for src in crate::runtime::script_with_deps("init") {
                w.eval(src, cx);
            }
            for src in crate::runtime::script_with_deps("lsp") {
                w.eval(src, cx);
            }
            w.eval_user_config(
                r#"(lsp-language "rust" 'extensions '("rs") 'command "rust-analyzer" 'format-on-save 'lsp)"#,
                Duration::from_secs(5),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();

        let win = cx.add_window(|window, cx| {
            let mut view = SettingsWindow::new(window, cx);
            view.active_tab = SettingsTab::Languages;
            view.expanded_lsp = Some("rust".into());
            view.fields
                .insert(FieldId::LspCommand, TextFieldState::new("rust-analyzer"));
            view
        });

        // Unchanged blur should NOT write a settings.json override or disable LSP.
        win.update(cx, |view, _, cx| {
            view.commit_field(FieldId::LspCommand, cx);
            assert!(
                !cx.global::<GuiSettingsState>()
                    .saved
                    .lsp_languages
                    .contains_key("rust")
            );
        })
        .unwrap();

        // Editing the command preserves runtime enabled=true and format_on_save=true.
        win.update(cx, |view, _, cx| {
            view.fields.insert(
                FieldId::LspCommand,
                TextFieldState::new("rust-analyzer --verbose"),
            );
            view.commit_field(FieldId::LspCommand, cx);
            let saved = cx
                .global::<GuiSettingsState>()
                .saved
                .lsp_languages
                .get("rust")
                .expect("edited LSP command should persist");
            assert!(saved.enabled, "runtime-enabled LSP must stay enabled");
            assert!(
                saved.format_on_save,
                "runtime format_on_save must be preserved"
            );
            assert_eq!(saved.command.as_deref(), Some("rust-analyzer --verbose"));
        })
        .unwrap();

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }

    #[gpui::test]
    fn settings_window_renders_every_tab_and_restores_default_control_url(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        crate::editor::set_fs_watcher_suppressed(true);

        cx.update(|cx| {
            cx.set_global(Theme::default());
            cx.set_global(Settings::default());
            cx.set_global(GuiSettingsState::default());
        });

        let win = cx.add_window(SettingsWindow::new);
        for &tab in SettingsTab::ALL {
            win.update(cx, |view, _, cx| {
                view.active_tab = tab;
                if tab == SettingsTab::Languages {
                    view.expanded_lsp = Some("scheme".into());
                }
                cx.notify();
            })
            .unwrap();
            cx.run_until_parked();
        }

        // Clearing Control Plane URL restores the default value in the field buffer.
        win.update(cx, |view, _, cx| {
            view.fields
                .insert(FieldId::MultiplexerControlUrl, TextFieldState::new("   "));
            view.commit_field(FieldId::MultiplexerControlUrl, cx);
            assert_eq!(
                view.fields[&FieldId::MultiplexerControlUrl].text,
                "https://controlplane.tailscale.com"
            );
        })
        .unwrap();

        let _ = std::fs::remove_file(crate::gui_settings::settings_path(
            &crate::runtime::config_directory(),
        ));
    }
}
