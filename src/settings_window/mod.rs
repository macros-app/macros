//! Native Settings OS window (`Macros → Settings…`, `Cmd-,` / `Ctrl-,`,
//! `M-x settings`).
//!
//! Opens as a standalone singleton window styled from the active [`Theme`].
//! Every change persists immediately to `<config_dir>/settings.json` (or
//! `<state_dir>/multiplexer/config.json` for Multiplexer settings) and broadcasts live across
//! all open [`Workspace`] windows.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{
    App, Bounds, ColorExt, Context, Entity, FocusHandle, Global, KeyDownEvent, ScrollHandle,
    SharedString, Subscription, WeakEntity, Window, WindowBounds, WindowHandle, WindowOptions, div,
    prelude::*, px, size,
};

use crate::editor::Editor;
use crate::gui_settings::{EditingMode, GuiSettings, GuiSettingsState, SavedLspConfig};
use crate::multiplexer::config::{
    AuthPolicyKind, SavedMultiplexerConfig, TransportMode, load_config as load_multiplexer_config,
    save_config as save_multiplexer_config,
};
use crate::multiplexer::multiplexer_state_dir;
use crate::plugins::{PluginRegistry, PluginSource, PluginStatus, SavedPlugin};
use crate::script::EditorCommand;
use crate::settings::{OptionValue, Settings};
use crate::theme::Theme;
use crate::workspace::workspace_windows;

mod controls;
mod languages_tab;
mod multiplexer_tab;
mod plugins_tab;
mod secrets_tab;
mod tabs;

use controls::Palette;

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
}

/// All currently live [`Editor`] entities across open [`Workspace`] windows.
fn live_editors(cx: &App) -> Vec<Entity<Editor>> {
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
                    } else if tab == SettingsTab::Secrets {
                        view.refresh_gpg_status(cx);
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
    let initial_glass = cx
        .try_global::<Settings>()
        .map(|s| s.liquid_glass())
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
    crate::glass::configure_window_options(&mut window_options, initial_glass);
    let Ok(handle) = cx.open_window(window_options, |window, cx| {
        cx.new(|cx| {
            let mut view = SettingsWindow::new(window, cx);
            if let Some(tab) = initial_tab {
                view.active_tab = tab;
                if tab == SettingsTab::Languages {
                    view.trigger_lsp_path_scan(cx);
                } else if tab == SettingsTab::Secrets {
                    view.refresh_gpg_status(cx);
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

// --- Cross-window live application helpers -----------------------------------

/// Set an editor option globally, persist it to `settings.json`, and sync every
/// open [`Workspace`] window.
pub(crate) fn apply_option_all_windows(key: &str, value: OptionValue, cx: &mut App) {
    cx.update_global::<Settings, _>(|settings, _| {
        settings.set(key.to_string(), value.clone());
    });
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.set_option(key, &value);
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.sync_settings_from_global(Some(key), cx));
    }
    cx.refresh_windows();
}

/// Remove an option from `settings.json` and restore its built-in (or plugin)
/// default across all open [`Workspace`] windows.
pub(crate) fn reset_option_all_windows(key: &str, cx: &mut App) {
    let builtin = cx
        .try_global::<GuiSettingsState>()
        .and_then(|s| s.builtin_options.get(key).cloned())
        .or_else(|| {
            cx.try_global::<PluginRegistry>()
                .and_then(|r| r.option_defaults.get(key).cloned())
        });
    cx.update_global::<Settings, _>(|settings, _| {
        if let Some(val) = builtin {
            settings.set(key.to_string(), val);
        } else {
            settings.remove(key);
        }
    });
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.remove_option(key);
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.sync_settings_from_global(Some(key), cx));
    }
    cx.refresh_windows();
}

/// Switch the color theme across all open windows and persist it to
/// `settings.json`.
pub(crate) fn apply_theme_all_windows(name: String, cx: &mut App) {
    let editors = live_editors(cx);
    if let Some(first) = editors.first() {
        first.update(cx, |ed, cx| {
            ed.load_theme_blocking(&name, cx);
        });
    }
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.theme = Some(name.clone());
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    for ed in &editors {
        ed.update(cx, |_, cx| cx.notify());
    }
    cx.refresh_windows();
}

/// Reset theme back to the built-in default and clear it from `settings.json`.
pub(crate) fn reset_theme_all_windows(cx: &mut App) {
    let builtin = cx
        .try_global::<GuiSettingsState>()
        .map(|s| s.builtin_theme_name().to_string())
        .unwrap_or_else(|| "macros-dark".to_string());
    let editors = live_editors(cx);
    if let Some(first) = editors.first() {
        first.update(cx, |ed, cx| {
            ed.load_theme_blocking(&builtin, cx);
        });
    }
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.theme = None;
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    for ed in &editors {
        ed.update(cx, |_, cx| cx.notify());
    }
    cx.refresh_windows();
}

/// Switch editing mode (Emacs / Evil / Helix) across every open [`Workspace`]
/// window and persist it to `settings.json`.
pub(crate) fn apply_editing_mode_all_windows(mode: EditingMode, cx: &mut App) {
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.set_editing_mode(mode, true, cx));
    }
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.editing_mode = Some(mode);
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    cx.refresh_windows();
}

/// Reset editing mode back to built-in default (Emacs) and clear it from
/// `settings.json`.
pub(crate) fn reset_editing_mode_all_windows(cx: &mut App) {
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| {
            ed.set_editing_mode(EditingMode::Emacs, true, cx)
        });
    }
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.editing_mode = None;
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    cx.refresh_windows();
}

/// Clear every saved GUI setting (`settings.json`) and restore built-in
/// defaults across all open windows.
pub(crate) fn reset_all_gui_settings(cx: &mut App) {
    let (builtin_options, builtin_theme) = cx
        .try_global::<GuiSettingsState>()
        .map(|s| {
            (
                s.builtin_options.clone(),
                s.builtin_theme_name().to_string(),
            )
        })
        .unwrap_or_else(|| (HashMap::new(), "macros-dark".to_string()));

    cx.update_global::<Settings, _>(|settings, _| {
        for key in crate::settings::KNOWN_OPTIONS {
            if let Some(val) = builtin_options.get(*key) {
                settings.set((*key).to_string(), val.clone());
            } else {
                settings.remove(key);
            }
        }
    });

    if cx.has_global::<GuiSettingsState>() {
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved = GuiSettings::default();
        });
        let _ = crate::gui_settings::save(&GuiSettings::default());
    }

    let editors = live_editors(cx);
    if let Some(first) = editors.first() {
        first.update(cx, |ed, cx| {
            ed.load_theme_blocking(&builtin_theme, cx);
        });
    }
    for ed in &editors {
        ed.update(cx, |ed, cx| {
            ed.set_editing_mode(EditingMode::Emacs, true, cx);
            ed.sync_settings_from_global(None, cx);
        });
    }
    cx.refresh_windows();
}

/// Open (or create) `init.scm` in the frontmost Workspace window and bring that
/// window forward.
pub(crate) fn open_init_scm_in_workspace(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            if let Some(win) = workspace_windows(cx).into_iter().next() {
                let _ = win.update(cx, |ws, window, cx| {
                    ws.editor().update(cx, |ed, cx| ed.open_init_scm(cx));
                    window.activate();
                });
            }
        });
    })
    .detach();
}

/// Dispatch an [`EditorCommand`] on the primary Multiplexer editor.
pub(crate) fn dispatch_multiplexer_command(cmd: EditorCommand, cx: &mut App) {
    if let Some(ed) = primary_multiplexer_editor(cx) {
        ed.update(cx, |ed, cx| ed.run_editor_command(cmd, cx));
    } else {
        // No workspace window open: still allow config/token mutations directly.
        let state_dir = multiplexer_state_dir();
        match cmd {
            EditorCommand::MultiplexerSetConfigField { key, value } => {
                let mut cfg = load_multiplexer_config(&state_dir);
                apply_multiplexer_field(&mut cfg, &key, &value);
                let _ = save_multiplexer_config(&state_dir, &cfg);
            }
            EditorCommand::MultiplexerHostRevokeToken(id) => {
                let _ = crate::multiplexer::tokens::revoke_paired_token(&state_dir, &id);
            }
            _ => {}
        }
    }
    cx.refresh_windows();
}

fn apply_multiplexer_field(cfg: &mut SavedMultiplexerConfig, key: &str, value: &str) {
    match key {
        "transport" => cfg.transport = TransportMode::parse(value),
        "device-name" => cfg.hostname = value.to_string(),
        "auth-policy" => cfg.auth_policy = AuthPolicyKind::parse(value),
        "allowlist" => {
            cfg.allowlist = value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
        "local-port" => {
            if let Ok(p) = value.parse::<u16>() {
                cfg.local_https_port = p;
            }
        }
        "control-url" => cfg.control_url = value.to_string(),
        "ephemeral" => cfg.ephemeral = value == "true" || value == "1",
        "auto-start" => cfg.auto_start = value == "true" || value == "1",
        "auto-reconnect" => cfg.auto_reconnect = value == "true" || value == "1",
        "resize-policy" => {
            cfg.resize_policy = crate::multiplexer::TerminalResizePolicy::parse(value)
        }
        "exclude-patterns" => {
            cfg.exclude_patterns = value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
        _ => {}
    }
}

/// Open the `*multiplexer*` dashboard buffer in the primary Workspace window and bring
/// it to the front.
pub(crate) fn open_multiplexer_dashboard_in_workspace(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            let windows = workspace_windows(cx);
            let target = windows
                .iter()
                .find(|w| {
                    w.read_with(cx, |ws, cx| {
                        ws.editor().read(cx).multiplexer_has_active_host()
                    })
                    .unwrap_or(false)
                })
                .copied()
                .or_else(|| windows.into_iter().next());
            if let Some(win) = target {
                let _ = win.update(cx, |ws, window, cx| {
                    ws.eval("(multiplexer)", cx);
                    window.activate();
                });
            }
        });
    })
    .detach();
}

/// Open the `*lsp-log*` buffer in the primary Workspace window.
pub(crate) fn open_lsp_log_in_workspace(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            if let Some(win) = workspace_windows(cx).into_iter().next() {
                let _ = win.update(cx, |ws, window, cx| {
                    ws.editor().update(cx, |ed, cx| {
                        ed.run_editor_command(EditorCommand::ListLspLog, cx)
                    });
                    window.activate();
                });
            }
        });
    })
    .detach();
}

/// Persist one language's LSP config to `settings.json` and apply it live
/// across all open editors.
pub(crate) fn apply_lsp_all_windows(lang: &str, cfg: SavedLspConfig, cx: &mut App) {
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state
                .saved
                .lsp_languages
                .insert(lang.to_string(), cfg.clone());
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.apply_lsp_config(lang, &cfg, cx));
    }
    cx.refresh_windows();
}

/// Remove a language's LSP override from `settings.json` and restore catalog
/// defaults across all open editors.
pub(crate) fn reset_lsp_all_windows(lang: &str, cx: &mut App) {
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.lsp_languages.remove(lang);
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    let default_cfg = crate::lsp_catalog::default_config_for(lang);
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.apply_lsp_config(lang, &default_cfg, cx));
    }
    cx.refresh_windows();
}

/// Restart a language's running LSP server across all open editors.
pub(crate) fn restart_lsp_all_windows(lang: &str, cx: &mut App) {
    for ed in live_editors(cx) {
        ed.update(cx, |ed, cx| ed.restart_lsp_language(lang, cx));
    }
    cx.refresh_windows();
}

/// Persist the updated `plugins` list to `settings.json`.
pub(crate) fn save_plugins_list(plugins: Vec<SavedPlugin>, cx: &mut App) {
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            state.saved.plugins = plugins;
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    cx.refresh_windows();
}

/// Load a plugin into every open editor window.
pub(crate) fn load_plugin_all_windows(plugin: &SavedPlugin, cx: &mut App) -> Result<(), String> {
    let mut first_err: Option<String> = None;
    let editors = live_editors(cx);
    if editors.is_empty() {
        let dir = crate::plugins::plugin_dir(plugin);
        let manifest = crate::plugins::load_manifest(&dir, &plugin.id);
        if cx.has_global::<PluginRegistry>() {
            cx.update_global::<PluginRegistry, _>(|reg, _| {
                reg.register_manifest(plugin.id.clone(), manifest);
            });
        }
        return Ok(());
    }
    for ed in editors {
        let res = ed.update(cx, |ed, cx| ed.load_gui_plugin(plugin, cx));
        if let Err(err) = res
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    }
    cx.refresh_windows();
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Enable or disable a saved plugin, persisting to `settings.json` and either
/// loading it live (on enable) or marking it `Restart to unload` (on disable).
pub(crate) fn set_plugin_enabled_all_windows(id: &str, enabled: bool, cx: &mut App) -> String {
    let mut target: Option<SavedPlugin> = None;
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            if let Some(p) = state.saved.plugins.iter_mut().find(|p| p.id == id) {
                p.enabled = enabled;
                target = Some(p.clone());
            }
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    let Some(plugin) = target else {
        return format!("Plugin \"{id}\" not found");
    };
    if enabled {
        match load_plugin_all_windows(&plugin, cx) {
            Ok(()) => format!("Enabled and loaded \"{id}\""),
            Err(err) => format!("Enabled \"{id}\", but load reported: {err}"),
        }
    } else {
        let was_loaded = cx
            .try_global::<PluginRegistry>()
            .and_then(|r| r.statuses.get(id))
            .is_some_and(|s| matches!(s, PluginStatus::Loaded));
        if cx.has_global::<PluginRegistry>() {
            cx.update_global::<PluginRegistry, _>(|reg, _| {
                reg.statuses.insert(
                    id.to_string(),
                    if was_loaded {
                        PluginStatus::PendingRestart
                    } else {
                        PluginStatus::Disabled
                    },
                );
            });
        }
        cx.refresh_windows();
        if was_loaded {
            format!("Disabled \"{id}\" (restart Macros to unload its bindings)")
        } else {
            format!("Disabled \"{id}\"")
        }
    }
}

/// Remove a plugin from `settings.json` (and delete its cloned directory under
/// `<config_dir>/packages` for Git plugins; local folders are never deleted).
pub(crate) fn remove_plugin_all_windows(id: &str, cx: &mut App) -> String {
    let mut removed: Option<SavedPlugin> = None;
    if cx.has_global::<GuiSettingsState>() {
        let mut to_save = None;
        cx.update_global::<GuiSettingsState, _>(|state, _| {
            if let Some(pos) = state.saved.plugins.iter().position(|p| p.id == id) {
                removed = Some(state.saved.plugins.remove(pos));
            }
            to_save = Some(state.saved.clone());
        });
        if let Some(saved) = to_save {
            let _ = crate::gui_settings::save(&saved);
        }
    }
    let Some(plugin) = removed else {
        return format!("Plugin \"{id}\" not found");
    };
    if matches!(plugin.source, PluginSource::Git { .. })
        && let Err(err) = crate::plugins::remove_git_plugin_dir(&plugin.id)
    {
        return format!("Removed \"{id}\" from settings, but failed to delete folder: {err}");
    }
    if cx.has_global::<PluginRegistry>() {
        cx.update_global::<PluginRegistry, _>(|reg, _| {
            reg.statuses.remove(id);
            reg.manifests.remove(id);
        });
    }
    cx.refresh_windows();
    format!("Removed plugin \"{id}\" (restart Macros to fully unload if it was active)")
}

// --- SettingsWindow view state -----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    General,
    Appearance,
    Editing,
    Languages,
    Plugins,
    Secrets,
    Multiplexer,
}

impl SettingsTab {
    const ALL: &'static [SettingsTab] = &[
        SettingsTab::General,
        SettingsTab::Appearance,
        SettingsTab::Editing,
        SettingsTab::Languages,
        SettingsTab::Plugins,
        SettingsTab::Secrets,
        SettingsTab::Multiplexer,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Editing => "Editing",
            SettingsTab::Languages => "Languages & LSP",
            SettingsTab::Plugins => "Plugins",
            SettingsTab::Secrets => "Secrets",
            SettingsTab::Multiplexer => "Server",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            SettingsTab::General => "Editing paradigm, startup behavior, and background services",
            SettingsTab::Appearance => "Theme, typography, cursor style, and window chrome",
            SettingsTab::Editing => "Indentation, wrapping, completion, and file handling",
            SettingsTab::Languages => {
                "Language servers, PATH detection, formatting, and live code intelligence"
            }
            SettingsTab::Plugins => {
                "Install Git or local Steel plugins and configure their options"
            }
            SettingsTab::Secrets => {
                "Encrypted authinfo.gpg credentials store for plugins and packages"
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
    Theme,
    FontFamily,
    CursorStyle,
    CompletionStyle,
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
            Self::Theme => "theme".into(),
            Self::FontFamily => "font-family".into(),
            Self::CursorStyle => "cursor-style".into(),
            Self::CompletionStyle => "completion-style".into(),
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

/// Minimal single-line text field buffer with char-indexed caret.
#[derive(Debug, Clone, Default)]
pub(super) struct TextFieldState {
    pub text: String,
    /// Caret position in Unicode scalar values (`0..=text.chars().count()`).
    pub cursor: usize,
}

impl TextFieldState {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub fn insert_str(&mut self, s: &str) {
        let clean: String = s.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if clean.is_empty() {
            return;
        }
        let idx = self.byte_index(self.cursor);
        self.text.insert_str(idx, &clean);
        self.cursor += clean.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_index(self.cursor);
        let start = self.byte_index(self.cursor - 1);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let len = self.text.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.text.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }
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
    pub(super) installed_fonts: Vec<String>,
    pub(super) lsp_detected_paths: HashMap<String, Option<PathBuf>>,
    pub(super) lsp_scanning: bool,
    pub(super) expanded_lsp: Option<String>,
    pub(super) expanded_plugin: Option<String>,
    pub(super) pending_plugin_install: Option<PendingPluginInstall>,
    pub(super) plugin_busy: Option<String>,
    pub(super) secrets_gpg_status: Option<Result<PathBuf, String>>,
    pub(super) secrets_busy: bool,
    pub(super) secrets_show_change_pass: bool,
    pub(super) revealed_secret: Option<(String, String, String)>,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) status_note: Option<StatusNote>,
    last_glass: Option<bool>,
    _editor_subs: Vec<Subscription>,
}

impl SettingsWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Collect installed system fonts once, pinning the bundled Lilex font
        // at the top so first-time users can always find the default easily.
        let mut fonts = window.text_system().all_font_names();
        fonts.sort_by_key(|f| f.to_ascii_lowercase());
        fonts.dedup();
        fonts.retain(|f| f != "Lilex" && f != "Macros Plot" && !f.starts_with('.'));
        fonts.insert(0, "Lilex".to_string());

        let mut this = Self {
            active_tab: SettingsTab::General,
            focus_handle: cx.focus_handle(),
            open_dropdown: None,
            active_field: None,
            fields: HashMap::new(),
            installed_fonts: fonts,
            lsp_detected_paths: HashMap::new(),
            lsp_scanning: false,
            expanded_lsp: None,
            expanded_plugin: None,
            pending_plugin_install: None,
            plugin_busy: None,
            secrets_gpg_status: None,
            secrets_busy: false,
            secrets_show_change_pass: false,
            revealed_secret: None,
            scroll_handle: ScrollHandle::new(),
            status_note: None,
            last_glass: None,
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

    pub(super) fn current_theme_name(&self, cx: &Context<Self>) -> String {
        if let Some(name) = cx.global::<Theme>().active_name() {
            return name.to_string();
        }
        cx.try_global::<GuiSettingsState>()
            .and_then(|s| s.saved.theme.clone())
            .unwrap_or_else(|| "macros-dark".to_string())
    }

    pub(super) fn current_multiplexer_config(&self, cx: &Context<Self>) -> SavedMultiplexerConfig {
        if let Some(ed) = primary_multiplexer_editor(cx) {
            return ed.read(cx).effective_multiplexer_config_app(cx);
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

    pub(super) fn focus_field(&mut self, id: FieldId, cx: &mut Context<Self>) {
        if let Some(prev) = self.active_field.clone()
            && prev != id
        {
            self.commit_field(prev, cx);
        }
        if id != FieldId::FontFilter {
            self.open_dropdown = None;
        }
        self.active_field = Some(id.clone());
        self.fields.entry(id).or_default().move_end();
        cx.notify();
    }

    pub(super) fn blur_active_field(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_field.take() {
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
            }
        }
        cx.notify();
    }

    pub(super) fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if self.open_dropdown.take().is_some() {
            if self.active_field == Some(FieldId::FontFilter) {
                self.active_field = None;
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
            FieldId::LspCommand => {
                if let Some(lang) = self.expanded_lsp.clone() {
                    let mut next = self.effective_lsp_config(&lang, None, cx);
                    next.command = (!value.is_empty()).then_some(value);
                    apply_lsp_all_windows(&lang, next, cx);
                    self.trigger_lsp_path_scan(cx);
                }
            }
            FieldId::PluginOption(key) => {
                apply_option_all_windows(&key, OptionValue::Str(value), cx);
            }
            FieldId::MultiplexerHostname => {
                dispatch_multiplexer_command(
                    EditorCommand::MultiplexerSetConfigField {
                        key: "device-name".into(),
                        value,
                    },
                    cx,
                );
            }
            FieldId::MultiplexerLocalPort => {
                if let Ok(port) = value.parse::<u16>()
                    && port > 0
                {
                    dispatch_multiplexer_command(
                        EditorCommand::MultiplexerSetConfigField {
                            key: "local-port".into(),
                            value: port.to_string(),
                        },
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
                    EditorCommand::MultiplexerSetConfigField {
                        key: "allowlist".into(),
                        value,
                    },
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
                    EditorCommand::MultiplexerSetConfigField {
                        key: "control-url".into(),
                        value: url,
                    },
                    cx,
                );
            }
            FieldId::MultiplexerExcludePatterns => {
                dispatch_multiplexer_command(
                    EditorCommand::MultiplexerSetConfigField {
                        key: "exclude-patterns".into(),
                        value,
                    },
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
                EditorCommand::MultiplexerPair {
                    pair_uri: target,
                    alias: alias_opt,
                },
                cx,
            );
            self.status_note = Some(StatusNote::Info("Pairing with remote host…".into()));
        } else {
            let alias = alias_opt
                .unwrap_or_else(|| crate::multiplexer::client::default_alias_for_url(&target));
            let note_alias = alias.clone();
            dispatch_multiplexer_command(
                EditorCommand::MultiplexerConnect {
                    alias,
                    url: target,
                    token: None,
                    fingerprint: None,
                    save: true,
                },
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
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if cmd_or_ctrl && ks.key.eq_ignore_ascii_case("a") {
            // Simple clear-on-select-all shortcut for single-line config fields,
            // or move to end; Backspace after Cmd+A clears cleanly. Let's clear
            // on Cmd+Backspace / Ctrl+U and keep Cmd+A non-destructive unless
            // followed by typing — for minimal single-line fields, Ctrl+U clears.
            self.fields.entry(field_id.clone()).or_default().move_end();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if (ks.modifiers.control && ks.key.eq_ignore_ascii_case("u"))
            || (cmd_or_ctrl && ks.key == "backspace")
        {
            self.fields.entry(field_id.clone()).or_default().clear();
            cx.notify();
            cx.stop_propagation();
            return;
        }

        match ks.key.as_str() {
            "backspace" => {
                self.fields.entry(field_id.clone()).or_default().backspace();
                cx.notify();
                cx.stop_propagation();
            }
            "delete" => {
                self.fields.entry(field_id.clone()).or_default().delete();
                cx.notify();
                cx.stop_propagation();
            }
            "left" => {
                self.fields.entry(field_id.clone()).or_default().move_left();
                cx.notify();
                cx.stop_propagation();
            }
            "right" => {
                self.fields
                    .entry(field_id.clone())
                    .or_default()
                    .move_right();
                cx.notify();
                cx.stop_propagation();
            }
            "home" => {
                self.fields.entry(field_id.clone()).or_default().move_home();
                cx.notify();
                cx.stop_propagation();
            }
            "end" => {
                self.fields.entry(field_id.clone()).or_default().move_end();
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
                    cx.notify();
                    cx.stop_propagation();
                }
            }
        }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Settings>();
        let ui_font = settings.font();
        let glass = settings.liquid_glass();
        if self.last_glass != Some(glass) {
            crate::glass::apply_window_background(window, glass);
            self.last_glass = Some(glass);
        }
        let theme = cx.global::<Theme>();
        let title_bar_bg = crate::glass::frame_bg(theme.title_bar_bg(), glass);
        let title_bar_fg = theme.title_bar_fg();
        let p = Palette::from_theme(theme, glass);

        let custom_title_bar = cfg!(any(target_os = "macos", target_os = "windows"));
        let title_bar = if custom_title_bar {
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
                .justify_center()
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
                bar = bar.child(crate::workspace::caption_buttons(window, title_bar_fg));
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
            let mut item = div()
                .id(("settings-tab", tab as usize))
                .px(px(9.))
                .py(px(5.5))
                .rounded(px(if glass { 7. } else { 5. }))
                .text_size(px(12.))
                .cursor(gpui::CursorStyle::PointingHand)
                .when(active, |d| {
                    let mut d = d.text_color(p.fg).font_weight(gpui::FontWeight::MEDIUM);
                    if glass {
                        d = d
                            .bg(crate::glass::pill_fill(p.control_bg, p.dark))
                            .border_1()
                            .border_color(crate::glass::floating_border(p.dark, p.border, true))
                            .shadow(crate::glass::pill_shadows(p.dark));
                    } else {
                        d = d.bg(p.active_bg);
                    }
                    d
                })
                .when(!active, |d| {
                    d.border_1()
                        .border_color(gpui::transparent_black())
                        .text_color(p.fg_muted)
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
                    } else if tab == SettingsTab::Languages {
                        this.trigger_lsp_path_scan(cx);
                    } else if tab == SettingsTab::Secrets {
                        this.refresh_gpg_status(cx);
                    } else if tab == SettingsTab::Plugins
                        && let Some(pid) = this.expanded_plugin.clone()
                    {
                        this.sync_plugin_option_fields(&pid, cx);
                    }
                    cx.notify();
                }))
                .child(tab.label());
            if glass {
                item = item.rounded_smoothing_ios();
            }
            nav_items = nav_items.child(item);
        }

        let has_gui_changes = cx
            .try_global::<GuiSettingsState>()
            .is_some_and(|s| !s.saved.is_empty());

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
            SettingsTab::Languages => self.render_languages_tab(&p, cx),
            SettingsTab::Plugins => self.render_plugins_tab(&p, cx),
            SettingsTab::Secrets => self.render_secrets_tab(&p, cx),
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
                            .rounded(px(if glass { 8. } else { 5. }))
                            .when(glass, |el| {
                                el.rounded_smoothing_ios()
                                    .bg(crate::glass::card_fill(p.card_bg, true))
                                    .shadow(crate::glass::card_shadows(p.dark))
                            })
                            .when(!glass, |el| el.bg(p.card_bg))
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
            .relative()
            .size_full()
            .bg(p.bg)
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

/// App-level read helpers on [`Editor`] used by [`SettingsWindow`] when reading
/// through `WindowHandle::read_with`.
impl Editor {
    pub(crate) fn effective_multiplexer_config_app(&self, cx: &App) -> SavedMultiplexerConfig {
        let mut cfg = load_multiplexer_config(&multiplexer_state_dir());
        let settings = cx.global::<Settings>();
        let defaults = Settings::default();
        let has_override = |key: &str| {
            cx.try_global::<GuiSettingsState>()
                .is_some_and(|s| s.is_option_overridden(key))
        };

        if has_override("multiplexer-transport")
            || settings.multiplexer_transport() != defaults.multiplexer_transport()
        {
            cfg.transport = TransportMode::parse(settings.multiplexer_transport());
        }
        if (has_override("multiplexer-hostname")
            || !settings.multiplexer_hostname().trim().is_empty())
            && !settings.multiplexer_hostname().trim().is_empty()
        {
            cfg.hostname = settings.multiplexer_hostname().trim().to_string();
        }
        if let Some(cli_name) = crate::launch::multiplexer_name_override() {
            cfg.hostname = cli_name;
        }
        if has_override("multiplexer-auth-policy")
            || settings.multiplexer_auth_policy() != defaults.multiplexer_auth_policy()
        {
            cfg.auth_policy = AuthPolicyKind::parse(settings.multiplexer_auth_policy());
        }
        if (has_override("multiplexer-local-https-port")
            || settings.multiplexer_local_https_port() != defaults.multiplexer_local_https_port())
            && settings.multiplexer_local_https_port() > 0
        {
            cfg.local_https_port = settings.multiplexer_local_https_port() as u16;
        }
        if (has_override("multiplexer-control-url")
            || settings.multiplexer_control_url() != defaults.multiplexer_control_url())
            && !settings.multiplexer_control_url().trim().is_empty()
        {
            cfg.control_url = settings.multiplexer_control_url().trim().to_string();
        }
        if has_override("multiplexer-ephemeral") {
            cfg.ephemeral = settings.multiplexer_ephemeral();
        }
        if settings.multiplexer_ephemeral() || crate::launch::multiplexer_ephemeral_override() {
            cfg.ephemeral = true;
        }
        if has_override("multiplexer-terminal-resize-policy")
            || settings.multiplexer_terminal_resize_policy()
                != defaults.multiplexer_terminal_resize_policy()
        {
            cfg.resize_policy = crate::multiplexer::TerminalResizePolicy::parse(
                settings.multiplexer_terminal_resize_policy(),
            );
        }
        if has_override("multiplexer-exclude-patterns")
            || !settings.multiplexer_exclude_patterns().trim().is_empty()
        {
            let extra: Vec<String> = settings
                .multiplexer_exclude_patterns()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !extra.is_empty() {
                cfg.exclude_patterns = extra;
            }
        }
        if has_override("multiplexer-auto-start")
            || settings.multiplexer_auto_start() != defaults.multiplexer_auto_start()
        {
            cfg.auto_start = settings.multiplexer_auto_start();
        }
        if has_override("multiplexer-auto-reconnect")
            || settings.multiplexer_auto_reconnect() != defaults.multiplexer_auto_reconnect()
        {
            cfg.auto_reconnect = settings.multiplexer_auto_reconnect();
        }
        cfg
    }

    pub(crate) fn multiplexer_ui_snapshot_app(
        &self,
        cx: &App,
    ) -> crate::script::MultiplexerUiSnapshot {
        self.build_multiplexer_ui_snapshot(Some(self.effective_multiplexer_config_app(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Workspace;
    use gpui::TestAppContext;
    use std::time::Duration;

    #[test]
    fn text_field_state_utf8_editing() {
        let mut f = TextFieldState::new("héllo");
        assert_eq!(f.cursor, 5);
        f.move_left();
        f.move_left();
        f.insert_str("★");
        assert_eq!(f.text, "hél★lo");
        f.backspace();
        assert_eq!(f.text, "héllo");
        f.move_home();
        f.delete();
        assert_eq!(f.text, "éllo");
        f.move_end();
        f.insert_str("!\nignored");
        assert_eq!(f.text, "éllo!ignored");
        f.clear();
        assert_eq!(f.text, "");
        assert_eq!(f.cursor, 0);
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
        ws.update(cx, |w, _, cx| w.apply_gui_settings(&gui, cx))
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
                w.editor().read(cx).effective_multiplexer_config_app(cx)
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
                w.editor().read(cx).effective_multiplexer_config_app(cx)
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
}
